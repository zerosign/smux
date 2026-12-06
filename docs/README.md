# smux Documentation

`smux` is a single-threaded Linux terminal multiplexer written in Rust (`calloop` + `rustix` + `portable_simd`), designed primarily around **foot** as its host terminal.

## Index

| Document | Scope |
| :--- | :--- |
| [architecture.md](architecture.md) | Module layout, ownership contracts, `Session` / `Workspace` / `Display` / `PtySession` lifecycles |
| [protocols.md](protocols.md) | VTE parser, wide-pair invariants, Sixel/Kitty graphics, OSC 7501/9/52/99, attention routing |
| [rendering.md](rendering.md) | `Compositor`, `Display`, SIMD differential scan, `FrameScheduler` kinetic governor |
| [layout-and-input.md](layout-and-input.md) | `BspArena` & `geom` algebra, keybinding trie, copy mode/selection, bracketed paste, clipboard |
| [ipc.md](ipc.md) | Unix domain socket control plane (`$SMUX_SOCK`), wire commands, single-threaded dispatch |
| [benchmarks.md](benchmarks.md) | `vtebench` A/B gate, 3-way comparison, PMU & `heaptrack` profiling |
