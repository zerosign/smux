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

Sequential `40×120` PTY benchmarks (`13ff959`) and the sandboxed `40×120` 5-terminal Wayland matrix (`c2dab04`) live in [BENCHMARKS.md](BENCHMARKS.md):

- **Snappy typing & Neovim:** Raw key echo hits **47.0 µs** p50 (`tmux` `82.4 µs`, `zellij` `241.8 µs`), `60 MB` colored ASCII flood finishes in **0.647 s** (`zellij` `1.806 s`, `tmux` `2.462 s`), and interactive Neovim + LSP sits at **1,421.7 µs** p50 / **3,752.1 µs** p90 (`tmux` `1,597.4` / `5,539.8 µs`, `zellij` `4,204.5` / `6,085.0 µs`).
- **Throughput:** Headless `vtebench` finishes `light_cells` in **3.0 ms** (`2.94 ms` mean vs `zellij` `3.63 ms`, `tmux` `29.12 ms`), `medium_cells` in **8.0 ms** (`zellij` `17.0 ms`, `tmux` `70.0 ms`), `sync_medium_cells` in **9.0 ms**, `unicode` in **8.0 ms**, and `dense_cells` in **20.0 ms** (`tmux` `246.0 ms`, `zellij` `13.0 ms`). Across `foot`, `alacritty`, `ghostty`, `kitty`, and `wezterm` at `40×120` (`c2dab04`), `smux` leads all multiplexers on `cursor_motion` (`8.16–8.79 ms`), `dense_cells` (`19.90–23.11 ms`), `light_cells` (`3.02–3.48 ms`), `medium_cells` (`8.51–9.59 ms`), and `sync_medium_cells` (`8.93–9.86 ms`).
- **Where it's still behind:** Regional `scrolling` sits at **281.0 ms** headless and **277.85–290.00 ms** across the 5 Wayland terminals (`zellij` `242.5 ms` headless / `246.64–264.38 ms` Wayland) due to row-movement L1D cache misses (`7.38%`), and `227×80` `vtebench` A/B checks show `cursor_motion` (`+36.3%`) and `medium_cells` (`+12.2%`) regressions vs the pre-refactor `/usr/bin/smux` binary.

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
