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
| [BENCHMARKS.md](BENCHMARKS.md) | Full `smux` vs `tmux` vs `zellij` and 5-terminal Wayland benchmark results |

## Benchmark Summary

Sequential `40×120` PTY and 5-terminal Wayland benchmarks (`master` @ `69e3241`) are recorded in [BENCHMARKS.md](BENCHMARKS.md):

- **Typing & Neovim (+LSP) latency:** Raw PTY echo p50 is **54.4 µs** (`tmux` `63.7 µs`, `zellij` `315.0 µs`), and interactive Neovim + LSP p50 is **1,022.7 µs** (`tmux` `1,212.5 µs`, `zellij` `2,107.9 µs`) with the fewest instructions (`4.13B` vs `4.78B` / `6.26B`).
- **Headless `vtebench` (`perf stat`):** `smux` leads on `dense_cells` (**20.0 ms** vs `39.0 ms` `zellij`, `249.0 ms` `tmux`), `medium_cells` (**9.0 ms**), `sync_medium_cells` (**9.0 ms**), `unicode` (**8.0 ms**), and `light_cells` (**4.0 ms**).
- **5-terminal Wayland matrix (`foot`, `alacritty`, `ghostty`, `kitty`, `wezterm`):** `smux` is fastest across all 5 terminals on `cursor_motion`, `dense_cells`, `light_cells`, `medium_cells`, and `sync_medium_cells`—often beating bare terminals via dirty-cell diffing and frame batching.
- **Known weak spot:** Regional `scrolling` sits at **286–298 ms** (`zellij` `235–265 ms`, `tmux` `316–334 ms`) due to cache misses (`IPC = 2.55`, `L1D_miss = 7.77%`, `LLC_miss = 8.46%`) rather than instruction count.
