# Architecture & Ownership

## 1. Design Principles

- **Single-threaded reactor (`calloop`)**: One event loop drives host stdin, PTY masters, `pidfd` child exit watches, the paste retry timer, `SIGWINCH`/`SIGCHLD`, and the Unix IPC listener — zero mutexes and zero background threads.
- **Parse, Don't Validate**: Protocols and configs are parsed once at the boundary into typed values (`ControlCommand::parse`, `KvHeader::parse`, `expand_key_seq`, `CopyInput`, `SwitcherInput`).
- **Latch, Never Queue**: Frame-coalesced state (`DamageTracker`, `SixelState`, `bell_latched`, `tab_bar` dirty flags) uses O(1) latches and `note_*` / `take_*` transitions rather than unbounded queues.
- **Data-oriented hot path**: Fixed-size `TerminalCell` grids, `memfd`-backed scrollback rings (`Buffer`), and reusable read/output buffers keep the PTY/VTE/render loop effectively allocation-free.

## 2. Module Layout (`smux/src/`)

| Domain | Modules | Responsibility |
| :--- | :--- | :--- |
| `config` | `config.rs` | Unified XDG `smux.toml` / `keybinds.toml` loader, `Config`, runtime `FeaturePolicy` |
| `parser/` | `mod.rs`, `params.rs`, `scan.rs` | SIMD ASCII run scanner + VT/CSI/OSC/DCS/APC state machine |
| `vte/` | `mod.rs` (private: `csi`, `cursor`, `dcs_apc`, `extras`, `graphics`, `host`, `modes`, `screen`, `sgr`, `sixel`, `text`) | `PaneGrid`, `VteDispatcher`, `VteViewport`, `HostEvent`, primary/alt screens, Sixel/Kitty ledgers |
| `term/` | `cell.rs`, `cursor.rs`, `damage.rs`, `pen.rs`, `ring.rs` | `TerminalCell` layout, wide-char pair helpers, row `DamageTracker`, `Pen`, `memfd` `Buffer` |
| `layout/` | `bsp.rs`, `geom.rs` | Index-based `BspArena`, split ratios, dividers, `Rect`/`CellSize`/`ColSpan`/`RowFlow` algebra |
| `ui/` | `builtin.rs`, `compositor.rs`, `simd.rs`, `sink.rs`, `scheduler.rs`, `tabbar.rs`, `switcher.rs`, `theme.rs` | Built-in palettes, double-buffered `Compositor`, AVX2/SSE2 cell diff, `Display`, `FrameScheduler`, chrome widgets |
| `input/` | `bindings.rs`, `mouse.rs`, `copy_mode.rs`, `paste.rs`, `clipboard.rs` | Keybinding trie, SGR mouse parser, scrollback/copy mode, `Paste` framer+timer, `Clipboard` |
| `mux/` | `session.rs`, `workspace.rs`, `tab.rs`, `pane.rs`, `input.rs`, `render.rs`, `pty.rs`, `attention.rs`, `ipc.rs`, `osc_7501.rs` | `Session` orchestrator, `Workspace`/`Tab`/`Pane`, frame composer, `PtySession`, `Attention`, IPC |

## 3. Core Lifecycles

- **`Session` (`mux/session.rs`)**: Top-level coordinator bridging `workspace`, `display`, `compositor`, `interaction`, `paste`, `clipboard`, `scheduler`, and `calloop`.
- **`Workspace`, `Tab`, `Pane` (`mux/workspace.rs`)**: Owns `tabs`, `active_tab_idx`, monotonic `next_tab_id` / `next_pane_id`, `stashed`, and `pid_to_pane`. `Pane` owns `PtySession`, `Buffer`, `Viewport`, `PaneGrid`, `SmuxParser`, and `CopyModeState` (including mouse `begin_selection` / `extend_selection` / `finish_selection`).
- **`PtySession` (`mux/pty.rs`)**: Owns non-blocking PTY master fd, child PID, queued `pending_out` writes (`EAGAIN` backpressure), and foreground-child exit detection (`child_exited` resets TUI-scoped modes on `PaneGrid::on_child_exit`).
- **`Display` (`ui/sink.rs`)**: Owns `HostStdout`, `FrameBuffer`, `PhysicalCursor`, `Pen`, and outer-terminal mirrors (`osc9`, `pointer`), exposing `begin_frame`, `clear_screen`, `emit`, `set_title`, `set_progress`, `set_pointer`, and `flush`.
- **`InteractionMode` (`mux/session.rs`)**: Exclusive modal UI state (`Normal | RenamingTab(String) | Switcher(PaneSwitcher) | DraggingSplit(SplitDragState)`).
- **`HostInfo` (`mux/session.rs`)**: Multiplexer `pid`, parent `terminal_pid`, controlling `tty`, and `sock_path`.
- **`Paste` (`input/paste.rs`) & `Clipboard` (`input/clipboard.rs`)**: `Paste` pairs `PasteFramer` (DEC 2004 framing) with `PasteFlush` (25 ms `timerfd`); `Clipboard` owns the internal copy buffer, `wl-copy` fallback, and OSC 52 generation.

## 4. Architectural Conventions, Constraints & Feature Gating

- **Layered Dependency DAG & Encapsulation**: Dependencies flow `parser` -> `vte` -> `mux` and `ui`, with **zero `mux` imports inside `ui/`** (for instance, `Attention::tab_badges` maps protocol `Urgency` down to `Option<char>` before calling `TabBar::note_badges`). Internal submodules under `vte/` are private behind `vte/mod.rs`; structs keep fields private by default behind accessors/state transitions (`Pane::label`, `Session::spawn_split`, `HostBridge::{track_sixel, track_graphics, untrack_pixels, take_pixels}`).
- **Typestates & Hot-Path Invariants**: VTE cell writes encode row/column bounds checking and wide-character tracking at the type level (`ScreenBuffer::ready_line` -> `ReadyLine` -> `WrittenSpan` and scoped `RowMut<'a>` in `vte/screen.rs`) instead of repeating manual clamping/bounds checks across callers.
- **Focused Trait Seams & Phase Composition**: Rather than assembling subsystem internals inline at call sites, capabilities are exposed through focused traits (`Widget`, `RenderBackend`, `FrameTx`, `FrameSink` in `ui/`; `VteViewport` in `vte/`; `PaneVisit`, `TabPanes` in `mux/`; `PixelSource` in `vte/host.rs`) and single-call lifecycle methods (`Attention::flush`, `Compositor::sync_pixels`, `FrameEvents::flush`).
- **Context-Driven Naming**: Modules, structs, and receivers carry the namespace instead of repeating prefixes or suffixes (`Attention::pane`, `Attention::tabs`, `Attention::tab_badges`, `Attention::flush`; `Pane::label`; `HostBridge::track_sixel`, `HostBridge::track_graphics`, `HostBridge::untrack_pixels`).
- **Single-Seam Compile-Time & Runtime Gating**:
  - **Cargo features (`Cargo.toml`)**: `attention`, `osc-7501`, `sixel`, `kitty-graphics` (grouped as `pixels`), `ipc`, `choose-tree`, and `mouse` swap one internal `imp` / `noop` module inside the owning module (`attention.rs`, `osc_7501.rs`, `ipc.rs`, `sixel.rs`, `graphics.rs`, `mouse.rs`, `switcher.rs`) behind an identical API. Call sites must avoid scattered `#[cfg]` branches, and `--no-default-features` builds must remain warning-clean.
  - **Runtime policy (`config.rs`)**: `FeaturePolicy` (loaded from `[features]` in `smux.toml`) controls `bell` (`BellMode`), `notifications`, `osc_7501`, `sixel`, `kitty_graphics`, `mouse`, `copy_mode`, and `bracketed_paste` at each feature owner's entry point.
- **Runtime & Platform Constraints**: Linux-only (`rustix` PTY/memfd/`pidfd`/`timerfd` + `calloop`), single-process and sessionless (no daemon persistence; closing the session exits cleanly), and lock-free single-threaded (no mutexes or background worker threads).
