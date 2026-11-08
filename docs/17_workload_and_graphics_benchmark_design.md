# Real-World Workloads & Graphics Protocols: Benchmark Design & Metrics

This document outlines the design and success metrics for benchmarking realistic technical terminal workloads (**Neovim**, **`btop` / `nvtop` system monitors**, and **split contention**) alongside terminal graphics protocols (**Sixel** vs. **Kitty Graphics Protocol**).

---

## 1. Problem Set 4: The Neovim Editing Workload Simulator

### Workload Characteristics
In interactive editing sessions, Neovim does not write plain ASCII. It emits:
1. **Dense 24-bit TrueColor SGR Streams**: `\x1b[38;2;180;120;240m\x1b[48;2;30;30;35m` before syntax tokens.
2. **Cursor Positioning (`CUP`)**: `\x1b[row;colH` between syntax tokens.
3. **Scroll Region Updates (`DECSTBM`)**: `\x1b[top;botr` followed by `\x1b[M` (delete line) or `\x1b[L` (insert line) when scrolling through a file.
4. **Floating Popups**: Autocomplete windows (`nvim-cmp`) overwriting a rectangular sub-region ($10 \times 40$ cells) and restoring it.

### Success Metrics:
- **Ingestion & Parsing Throughput**: $> 500,000\text{ characters/s}$ through the VTE parser and into the double-mapped virtual ring buffer.
- **Incremental Diff Latency**: $< 2.0\,\mu\text{s}$ per frame update when Neovim modifies code lines.

---

## 2. Problem Set 5: System Monitor Contention (`btop` + Neovim Split)

### The Contention Hazard
When running a 50/50 split on screen:
- **Pane 1**: `btop` updating at 10 Hz, emitting dense Braille curves (`U+2800`–`U+28FF`) with full-viewport TrueColor gradients.
- **Pane 2**: `neovim` where the user is actively typing.

In unoptimized multiplexers (naive tmux/zellij), `btop`'s high-frequency frame emission blocks the main thread or saturates the output queue, causing keystrokes in Neovim to suffer from high latency jitter.

### Success Metrics:
- **Keystroke Latency Under Contention**:
  - Uncontended Keystroke Latency: $< 1.0\,\mu\text{s}$.
  - Contended Keystroke Latency (with `btop` blasting at 10 Hz): Mean $< 2.0\,\mu\text{s}$, p99 $< 5.0\,\mu\text{s}$.
  - The multiplexer must prioritize `STDIN` reads to the active pane over background redraw composition.

---

## 3. Problem Set 6: Terminal Graphics Protocols (Sixel vs. Kitty vs. `/dev/shm`)

### The Split Clipping Challenge
When a child process outputs a graphics image (e.g. 400x300 pixels) inside a split pane:
- If the pane is only 200 pixels wide, the image **must be clipped** to the pane's right border so it does not spill over into neighboring panes.
- **Protocols Evaluated**:
  1. **Sixel (`DCS q ... ST`)**: 6-pixel vertical raster bands. The multiplexer must parse Sixel characters and truncate raster columns exceeding the pane boundary.
  2. **Kitty Graphics Protocol (Base64 payload)**: `\x1b_Ga=T,f=32,s=400,v=300;[Base64]\x1b\\`. Multiplexer parses placement geometry and rewrites width/offset parameters.
  3. **Kitty Shared Memory (`/dev/shm`)**: `\x1b_Ga=T,f=32,s=400,v=300,t=s;[shm_key]\x1b\\`. Multiplexer inspects the shm header and forwards the shm key directly to the host terminal without decoding or copying pixel bytes.

### Success Metrics:
- **Sixel Raster Clipping Throughput**: $> 50\,\text{MB/s}$.
- **Kitty `/dev/shm` Forwarding Latency**: $< 1.0\,\mu\text{s}$ (zero-copy memory transfer).
