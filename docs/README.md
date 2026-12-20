# smux

`smux` is a fast, single-process Linux terminal multiplexer written in Rust. It runs right on top 
of your existing terminal (tested best on **foot**, **rio**, and **alacritty**) and skips background 
daemons and session persistence in favor of low-latency tiling, tabs, and pane management.

![smux preview](assets/snapshot.jpg)

> [!WARNING]
> This is mostly an AI-assisted project built while exploring terminal internals. 
> It has been my daily driver on  Linux for ~1 month and is solid in everyday use, 
> though some low-level corners are still evolving. Only Linux is supported/tested right now.
> 
> However, currently the current codebase are influx for refactoring and at this
> point I think I'm comfortable enough to maintain it myself.

## What You Get

| Feature | Supported | What it does |
| :--- | :---: | :--- |
| **Tiling & Splits** | Yes | Vertical/horizontal splits, flip split direction, swap sibling panes, and directional focus |
| **Resize & Zoom** | Yes | Resize panes from the keyboard or by dragging dividers with the mouse, plus one-key pane zoom |
| **Stash / Unstash** | Yes | Park a pane in the background without killing it, then restore it later as a split or tab |
| **Tabs** | Yes | 1-row rectangular pill tabs at the **top** or **bottom**, rename tabs, jump with `1..9` or next/prev |
| **Pane Switcher** | Yes | Interactive tree overlay showing tabs, splits, stashed panes, working directories, and status badges |
| **Vi Copy Mode & Search** | Yes | Scrollback navigation, visual selection (`wl-copy` + OSC 52), `/` search, and bracketed paste |
| **Mouse Support** | Yes | Click tabs, focus panes, drag dividers, select text, and forward mouse events to TUI apps |
| **Customization** | Yes | `smux.toml` (7 built-in themes, custom hex tab/border colors, top/bottom bar) & `keybinds.toml` |
| **Graphics & Modern VT** | Yes | Sixel, host-gated Kitty graphics, TrueColor, undercurl, synchronized output, and OSC notifications |
| **Automation (IPC)** | Yes | Scriptable over a Unix socket (`$SMUX_SOCK`) |
| **Persistent Attach/Detach** | No | Intentionally sessionless—detaching exits `smux` cleanly |
| **Plugins / WASM** | No | Native Rust only |



## How Fast Is It?

Sequential `40×120` PTY and 5-terminal Wayland benchmarks (`master` @ `69e3241`) live in [BENCHMARKS.md](BENCHMARKS.md):

- **Snappy typing & Neovim:** Raw key echo hits **54.4 µs** p50 (`tmux` `63.7 µs`, `zellij` `315.0 µs`), and 
  interactive Neovim + LSP sits at **1,022.7 µs** p50 (`tmux` `1,212.5 µs`, `zellij` `2,107.9 µs`).
- **Throughput:** Headless `vtebench` finishes `dense_cells` in **20.0 ms** (`zellij` `39.0 ms`, 
  `tmux` `249.0 ms`), `medium_cells` in **9.0 ms**, `unicode` in **8.0 ms**, and `light_cells` in 
  **4.0 ms**. Across `foot`, `alacritty`, `ghostty`, `kitty`, and `wezterm`, `smux` leads on 
  every frame-diffable workload.
- **Where it's still behind:** Regional `scrolling` sits around **286–298 ms** (`zellij` `235–265 ms`, `tmux` `316–334 ms`) 
  due to row-movement cache misses.

## Documentation Index

| Document | Covers |
| :--- | :--- |
| [architecture.md](architecture.md) | Module layout, ownership contracts, architectural conventions, and lifecycles |
| [protocols.md](protocols.md) | VTE parser, wide chars, Sixel/Kitty graphics, OSC protocols, and attention routing |
| [rendering.md](rendering.md) | Compositor, SIMD row diffing, and frame pacing |
| [layout-and-input.md](layout-and-input.md) | BSP split layout, keybinding trie, copy mode, paste, and clipboard |
| [ipc.md](ipc.md) | Unix domain socket control plane (`$SMUX_SOCK`) |
| [benchmarks.md](benchmarks.md) | How to run the `vtebench`, event-loop, and `perf` harnesses |
| [BENCHMARKS.md](BENCHMARKS.md) | Full `smux` vs `tmux` vs `zellij` and 5-terminal benchmark tables |
