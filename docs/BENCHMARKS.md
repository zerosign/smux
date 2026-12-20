# Benchmarks: `smux` vs `tmux` vs `zellij` (and 5 Wayland Terminals)

All measurements below were run sequentially against `smux` release builds on Linux: Sections 1–2 at `master` @ `13ff959` (`40×120` headless PTY, binary `1,374.3 KiB` vs `tmux` `1,697.6 KiB` and `zellij` `92,675.5 KiB`) and Section 3 at `master` @ `c2dab04` (sandboxed `40×120` outer Wayland geometry across all 5 terminals).

---

## 1. Event-Loop, Flood & Interactive Latency (`40×120` PTY, `bench_3way.py`)

- **Idle wakeups (1.5 s, median of 3):** `sleep 1.5` under `perf stat`.
- **ASCII flood (60 MB, median of 3):** Colored `INFO` lines streamed through each multiplexer.
- **Raw typing:** 100 samples (+10 warmup) echoing single bytes through a raw PTY child.
- **Neovim + LSP:** 3 interleaved rounds (after warmup) on [cursor.rs](file:///home/zerosign/Repositories/devtool/console/smux/src/term/cursor.rs) with user Neovim config/LSP, plus `perf stat` counters.

| Workload | Mux | Primary Metric | Secondary / Tail | `task-clock` | Instructions / Cycles |
| :--- | :--- | ---: | ---: | ---: | ---: |
| **`idle_wakeups` (1.5 s)** | `smux` | **1.522 s** wall | 1,151 B out | **5.79 ms** | **3.52M** insn / **3.41M** cyc |
| | `tmux` | 1.548 s wall | 1,230 B out | 21.35 ms | 67.33M insn / 25.21M cyc |
| | `zellij` | 2.779 s wall | 7,317 B out | 460.46 ms | 2.16B insn / 762.12M cyc |
| **`ascii_flood` (60 MB)** | `smux` | **0.647 s** wall | **6,226 B** rendered | **1,151.88 ms** | **1.50B** insn / **479.40M** cyc |
| | `tmux` | 2.462 s wall | 63,596,618 B rendered | 3,105.65 ms | 19.22B insn / 4,500.47M cyc |
| | `zellij` | 1.806 s wall | 144,518 B rendered | 2,193.09 ms | 5.43B insn / 1,819.59M cyc |
| **Raw typing (100 samples)** | `smux` | **47.0 µs** p50 | **59.4 µs** p90 / **69.5 µs** p99 | — | — |
| | `tmux` | 82.4 µs p50 | 92.8 µs p90 / 197.6 µs p99 | — | — |
| | `zellij` | 241.8 µs p50 | 287.4 µs p90 / 430.8 µs p99 | — | — |
| **Neovim + LSP (3 rounds)** | `smux` | **1,421.7 µs** p50 | **3,752.1 µs** p90 | **440.19 ms** | **686.80M** cyc |
| | `tmux` | 1,597.4 µs p50 | 5,539.8 µs p90 | 473.27 ms | 742.78M cyc |
| | `zellij` | 4,204.5 µs p50 | 6,085.0 µs p90 | 990.63 ms | 1,540.57M cyc |

---

## 2. Headless `vtebench` + `perf stat` (`40×120` PTY)

Sequential `vtebench` runs (`--max-secs 5`, `--warmup 1`) wrapped with `perf stat`.

| Workload | Mux | Median (Mean) | `task-clock` | Instructions | IPC | `br_miss` | `L1D_miss` | `ctx_sw` |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **`dense_cells`** | `smux` | 20.0 ms (20.34) | 10,902.7 ms | **40.83B** | **4.60** | **0.09%** | 0.26% | 0 |
| | `tmux` | 246.0 ms (247.52) | **8,858.9 ms** | 52.96B | 4.19 | 0.23% | **0.14%** | 0 |
| | `zellij` | **13.0 ms** (**13.28**) | 11,290.2 ms | 45.63B | 3.66 | 0.21% | 0.89% | 0 |
| **`medium_cells`** | `smux` | **8.0 ms** (**8.63**) | 8,332.3 ms | **33.62B** | 4.22 | 0.41% | 1.55% | 0 |
| | `tmux` | 70.0 ms (70.73) | **5,696.6 ms** | 42.44B | **4.28** | **0.26%** | **0.32%** | 0 |
| | `zellij` | 17.0 ms (17.88) | 9,473.6 ms | 37.21B | 3.29 | 0.49% | 0.82% | 0 |
| **`sync_medium_cells`** | `smux` | **9.0 ms** (**9.17**) | 8,307.5 ms | **33.92B** | 4.25 | 0.39% | 1.50% | 0 |
| | `tmux` | 56.0 ms (66.16) | **5,714.2 ms** | 44.33B | **4.48** | **0.21%** | **0.29%** | 0 |
| | `zellij` | 18.0 ms (17.41) | 9,604.5 ms | 37.96B | 3.32 | 0.46% | 0.80% | 0 |
| **`unicode`** | `smux` | **8.0 ms** (**8.34**) | 7,543.2 ms | 42.45B | **5.76** | **0.06%** | 0.79% | 0 |
| | `tmux` | 300.0 ms (301.76) | **5,606.0 ms** | 55.43B | 5.14 | 0.18% | **0.16%** | 0 |
| | `zellij` | 11.0 ms (11.56) | 9,992.0 ms | **38.25B** | 3.32 | 0.26% | 0.84% | 0 |
| **`light_cells`** | `smux` | **3.0 ms** (**2.94**) | 9,502.5 ms | **16.01B** | 4.08 | 0.35% | 4.02% | 0 |
| | `tmux` | 29.0 ms (29.12) | **5,991.7 ms** | 41.65B | **4.52** | **0.07%** | **0.38%** | 0 |
| | `zellij` | **3.0 ms** (3.63) | 16,956.8 ms | 38.60B | 3.77 | 0.40% | 2.23% | 0 |
| **`scrolling`** | `smux` | 281.0 ms (285.13) | **10,886.2 ms** | **14.04B** | 2.67 | 0.48% | 7.38% | 0 |
| | `tmux` | 337.0 ms (333.77) | 11,378.7 ms | 42.45B | **4.25** | **0.13%** | 1.37% | 0 |
| | `zellij` | **242.5 ms** (**246.22**) | 13,732.3 ms | 19.84B | 3.50 | 0.32% | **0.38%** | 0 |

---

## 3. 5-Terminal × 4-Multiplexer `vtebench` Matrix (Wayland, `c2dab04`)

Sequential runs across all 20 combinations at `master` @ `c2dab04` (`--max-secs 4`, `--warmup 1`) via [bench_terminals.py](file:///home/zerosign/Repositories/devtool/console/smux/benchmarks/bench_terminals.py) with sandboxed configs (`Noto Sans Mono` 11pt, zero padding, no decorations, isolated `$XDG_CONFIG_HOME` / `$XDG_STATE_HOME`, and normalized `40×120` outer window geometry on `wayland-1` / `niri`; values are **avg ms**, lower is better).

| Terminal | Mux | Size | `cursor_motion` | `dense_cells` | `light_cells` | `medium_cells` | `sync_medium_cells` | `scrolling` | `scrolling_fullscreen` | `unicode` |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `foot` | `none` | 40x120 | **6.62** | **21.54** | 6.50 | 14.95 | 16.03 | 272.31 | 10.78 | 36.25 |
| `foot` | `smux` | 39x120 | 8.79 | 23.11 | **3.48** | **9.59** | **9.86** | 277.85 | 10.32 | 15.43 |
| `foot` | `tmux` | 39x120 | 79.24 | 257.25 | 32.43 | 59.49 | 69.12 | 336.00 | 38.79 | 286.79 |
| `foot` | `zellij` | 38x120 | 15.41 | 37.95 | 3.90 | 21.14 | 20.49 | **264.38** | **10.09** | **11.72** |
| `alacritty` | `none` | 40x120 | 9.80 | 28.74 | 10.51 | 13.26 | 14.46 | **256.14** | 13.17 | 10.53 |
| `alacritty` | `smux` | 39x120 | **8.20** | **20.58** | **3.04** | **8.76** | **9.29** | 282.33 | 10.25 | **8.41** |
| `alacritty` | `tmux` | 39x120 | 76.30 | 248.41 | 29.94 | 73.24 | 67.49 | 330.09 | 36.30 | 303.57 |
| `alacritty` | `zellij` | 38x120 | 14.95 | 37.29 | 3.37 | 21.27 | 20.79 | 257.36 | **10.06** | 11.49 |
| `ghostty` | `none` | 40x120 | **7.30** | 31.87 | 3.13 | 11.21 | 11.63 | 313.36 | 12.02 | **3.26** |
| `ghostty` | `smux` | 39x120 | 8.31 | **20.35** | **3.02** | **9.06** | **9.28** | 282.92 | 10.27 | 8.59 |
| `ghostty` | `tmux` | 39x120 | 78.41 | 257.69 | 31.17 | 77.50 | 66.62 | 335.70 | 39.05 | 306.57 |
| `ghostty` | `zellij` | 38x120 | 15.24 | 38.07 | 3.71 | 21.27 | 21.06 | **253.79** | **10.12** | 11.60 |
| `kitty` | `none` | 40x120 | 13.96 | 29.53 | 4.95 | 14.52 | 27.75 | 300.08 | 10.84 | 204.25 |
| `kitty` | `smux` | 39x120 | **8.30** | **19.90** | **3.06** | **8.51** | **8.99** | 287.08 | **9.98** | **9.29** |
| `kitty` | `tmux` | 39x120 | 76.98 | 249.24 | 29.83 | 72.36 | 69.07 | 330.82 | 36.02 | 296.71 |
| `kitty` | `zellij` | 38x120 | 14.98 | 37.08 | 3.30 | 21.19 | 20.92 | **249.71** | 9.99 | 11.76 |
| `wezterm` | `none` | 40x120 | 37.81 | 164.52 | 100.78 | 148.41 | 224.67 | 327.27 | 49.86 | 573.71 |
| `wezterm` | `smux` | 39x120 | **8.16** | **20.57** | **3.09** | **8.81** | **8.93** | 290.00 | 10.02 | 25.52 |
| `wezterm` | `tmux` | 39x120 | 78.51 | 252.12 | 29.35 | 66.75 | 67.73 | 325.64 | 35.24 | 274.40 |
| `wezterm` | `zellij` | 38x120 | 15.27 | 38.05 | 3.50 | 20.81 | 20.69 | **246.64** | **9.93** | **11.39** |

---

## 4. Key Findings

- **Event-loop & interactive latency (`13ff959`):** `smux` leads on `idle_wakeups` (`5.79 ms` `task-clock` / `3.52M` insn vs `21.35 ms` `tmux` and `460.46 ms` `zellij`), `ascii_flood` (`0.647 s`, `6,226 B` rendered vs `2.462 s` `tmux` and `1.806 s` `zellij`), raw typing (`47.0 µs` p50), and Neovim + LSP (`1,421.7 µs` p50, `3,752.1 µs` p90).
- **Headless `vtebench` (`13ff959`, `40×120`):** `smux` leads on `medium_cells` (`8.0 ms`), `sync_medium_cells` (`9.0 ms`), `unicode` (`8.0 ms`, `5.76` IPC, `0.06%` `br_miss`), and `light_cells` (`3.0 ms`, `2.94 ms` mean); `zellij` leads on `dense_cells` (`13.0 ms` vs `20.0 ms` `smux`) and `scrolling` (`242.5 ms` vs `281.0 ms` `smux`), where `smux` executes the fewest instructions (`14.04B`) at `IPC = 2.67` with `L1D_miss = 7.38%`.
- **Sandboxed 5-terminal Wayland matrix (`c2dab04`, normalized `40×120`):**
  - Across all 5 terminals, `smux` outperforms `tmux` and `zellij` on `cursor_motion` (`8.16–8.79 ms` vs `14.95–15.41 ms` `zellij`, `76.30–79.24 ms` `tmux`), `dense_cells` (`19.90–23.11 ms` vs `37.08–38.07 ms` `zellij`, `248.41–257.69 ms` `tmux`), `light_cells` (`3.02–3.48 ms`), `medium_cells` (`8.51–9.59 ms`), and `sync_medium_cells` (`8.93–9.86 ms`), often beating bare `none` thanks to dirty-cell diffing and frame batching.
  - On `scrolling`, `zellij` still leads across all 5 terminals (`246.64–264.38 ms` vs `277.85–290.00 ms` `smux` and `325.64–336.00 ms` `tmux`).
- **A/B vs pre-refactor `/usr/bin/smux` (`227×80` `vtebench` & event-loop):**
  - `bench_event_loop.py` shows `neovim_lsp_interactive` improved on tail/CPU (`1,868.6` vs `1,909.3 µs` p50; `3,598.6` vs `6,513.1 µs` p90; `2,365.49` vs `3,275.12 ms` `task-clock`), while `static_tab_tui` dropped `4.58%` wall time (`0.0383 s` vs `0.0402 s`).
  - `bench_vtebench_ab.py` (`3` paired runs) passed within the `10%` threshold on `9/12` suites (`light_cells` `-2.3%`, `scrolling*` `+0.1%`..`+2.5%`, `unicode` `+6.0%`, `dense_cells` `+9.6%`) and flagged regressions on `cursor_motion` (`+36.3%`: `32.83 ms` -> `44.73 ms`), `medium_cells` (`+12.2%`: `9.54 ms` -> `10.70 ms`), and `sync_medium_cells` (`+12.1%`: `9.67 ms` -> `10.84 ms`).
