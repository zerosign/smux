# smux Documentation

`smux` is a single-threaded, **non-persistent** Linux terminal multiplexer written in Rust (`calloop` + `rustix` + `portable_simd`), designed primarily around **foot** as its host terminal. Unlike `tmux` (which runs a persistent background server with attach/detach sessions), `smux` is a single-process, sessionless alternative focused strictly on fast tiling, tabs, and pane management.

> [!WARNING]
> This is mostly an AI-assisted project created while still learning parts of the codebase. While the core structure is understood, some low-level details may be missed or incomplete. That said, it has been in daily use for ~1 month and is quite stable in **foot** and **rio** in Linux (it's only being tested in Linux).

## Index

| Document | Scope |
| :--- | :--- |
| [architecture.md](architecture.md) | Module layout, ownership contracts, `Session` / `Workspace` / `Display` / `PtySession` lifecycles |
| [protocols.md](protocols.md) | VTE parser, wide-pair invariants, Sixel/Kitty graphics, OSC 7501/9/52/99, attention routing |
| [rendering.md](rendering.md) | `Compositor`, `Display`, SIMD differential scan, `FrameScheduler` kinetic governor |
| [layout-and-input.md](layout-and-input.md) | `BspArena` & `geom` algebra, keybinding trie, copy mode/selection, bracketed paste, clipboard |
| [ipc.md](ipc.md) | Unix domain socket control plane (`$SMUX_SOCK`), wire commands, single-threaded dispatch |
| [benchmarks.md](benchmarks.md) | `vtebench` A/B gate, 3-way comparison, PMU & `heaptrack` profiling |
