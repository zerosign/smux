# Benchmarks: `smux` vs `tmux` vs `zellij` (and 5 Wayland Terminals)

Sections 1, 2, and 4 were re-measured sequentially against the `smux` release build (`master` @ `13ff959`, binary `1,374.3 KiB` vs `tmux` `1,697.6 KiB` and `zellij` `92,675.5 KiB`) on Linux. Section 3 preserves the earlier `master` @ `69e3241` 5-terminal Wayland matrix.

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

## 3. 5-Terminal × 4-Multiplexer `vtebench` Matrix (Wayland, `69e3241`)

Historical sequential runs across all 20 combinations at `master` @ `69e3241` (`--max-secs 4`, `--warmup 1`, default Wayland window geometry per terminal; values are **avg ms**, lower is better).

| Terminal | Mux | `cursor_motion` | `dense_cells` | `light_cells` | `medium_cells` | `sync_medium_cells` | `scrolling` | `scrolling_fullscreen` | `unicode` |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `foot` | `none` | 8.58 | 9.57 | 6.29 | 11.87 | 13.78 | 287.83 | 9.70 | 35.46 |
| `foot` | `smux` | **8.13** | **7.46** | **3.49** | **9.72** | **9.76** | 296.08 | **8.42** | 17.94 |
| `foot` | `tmux` | 283.73 | 825.00 | 30.96 | 75.92 | 63.10 | 317.27 | 31.55 | 455.33 |
| `foot` | `zellij` | 69.81 | 173.57 | 5.04 | 20.39 | 18.21 | **234.80** | 9.07 | **12.67** |
| `alacritty` | `none` | 12.14 | 17.75 | 10.16 | 13.02 | 13.95 | **256.23** | 12.48 | 10.89 |
| `alacritty` | `smux` | **8.60** | **11.84** | **3.26** | **9.63** | **9.52** | 292.25 | 8.44 | **8.82** |
| `alacritty` | `tmux` | 273.33 | 831.00 | 32.28 | 70.91 | 62.77 | 321.36 | 32.60 | 418.70 |
| `alacritty` | `zellij` | 67.18 | 151.85 | 5.22 | 20.19 | 18.77 | 264.77 | **7.99** | 12.73 |
| `ghostty` | `none` | **27.14** | 123.09 | 4.70 | 10.79 | 11.06 | 313.55 | 10.20 | **3.96** |
| `ghostty` | `smux` | 28.84 | **82.65** | **4.44** | **9.69** | **9.79** | 295.25 | **8.38** | 8.99 |
| `ghostty` | `tmux` | 310.46 | 914.20 | 36.14 | 73.96 | 62.73 | 333.91 | 33.67 | 446.56 |
| `ghostty` | `zellij` | 70.63 | 180.00 | 5.84 | 20.30 | 18.45 | **251.07** | 9.06 | 13.50 |
| `kitty` | `none` | 61.65 | 132.74 | 8.11 | 15.29 | 76.87 | 301.42 | 8.61 | 424.00 |
| `kitty` | `smux` | **33.79** | **98.22** | **5.43** | **9.72** | **9.76** | 298.33 | **8.16** | 110.47 |
| `kitty` | `tmux` | 357.25 | 1048.00 | 41.52 | 70.72 | 65.54 | 316.36 | 32.81 | 434.20 |
| `kitty` | `zellij` | 89.87 | 209.15 | 6.25 | 21.69 | 19.25 | **246.29** | 8.96 | **13.83** |
| `wezterm` | `none` | 73.80 | 137.57 | 91.36 | 117.31 | 256.44 | 326.00 | 51.52 | 400.09 |
| `wezterm` | `smux` | **12.60** | **17.46** | **3.43** | **9.02** | **10.67** | 289.00 | 10.95 | 15.98 |
| `wezterm` | `tmux` | 139.76 | 217.79 | 32.72 | 70.30 | 80.08 | 323.55 | 32.40 | 412.10 |
| `wezterm` | `zellij` | 28.54 | 33.97 | 4.53 | 21.41 | 20.73 | **249.57** | **9.31** | **12.05** |

*(Note: Each terminal ran at its own default initial window size, so smaller default windows like `foot`/`alacritty`/`wezterm` report lower absolute ms on `dense_cells` than maximized/fullscreen windows.)*

---

## 4. Key Findings

- **Event-loop & interactive latency (`13ff959`):** `smux` leads on `idle_wakeups` (`5.79 ms` `task-clock` / `3.52M` insn vs `21.35 ms` `tmux` and `460.46 ms` `zellij`), `ascii_flood` (`0.647 s`, `6,226 B` rendered vs `2.462 s` `tmux` and `1.806 s` `zellij`), raw typing (`47.0 µs` p50), and Neovim + LSP (`1,421.7 µs` p50, `3,752.1 µs` p90).
- **Headless `vtebench` (`13ff959`, `40×120`):** `smux` leads on `medium_cells` (`8.0 ms`), `sync_medium_cells` (`9.0 ms`), `unicode` (`8.0 ms`, `5.76` IPC, `0.06%` `br_miss`), and `light_cells` (`3.0 ms`, `2.94 ms` mean); `zellij` leads on `dense_cells` (`13.0 ms` vs `20.0 ms` `smux`) and `scrolling` (`242.5 ms` vs `281.0 ms` `smux`), where `smux` executes the fewest instructions (`14.04B`) at `IPC = 2.67` with `L1D_miss = 7.38%`.
- **A/B vs pre-refactor `/usr/bin/smux` (`227×80` `vtebench` & event-loop):**
  - `bench_event_loop.py` shows `neovim_lsp_interactive` improved on tail/CPU (`1,868.6` vs `1,909.3 µs` p50; `3,598.6` vs `6,513.1 µs` p90; `2,365.49` vs `3,275.12 ms` `task-clock`), while `static_tab_tui` dropped `4.58%` wall time (`0.0383 s` vs `0.0402 s`).
  - `bench_vtebench_ab.py` (`3` paired runs) passed within the `10%` threshold on `9/12` suites (`light_cells` `-2.3%`, `scrolling*` `+0.1%`..`+2.5%`, `unicode` `+6.0%`, `dense_cells` `+9.6%`) and flagged regressions on `cursor_motion` (`+36.3%`: `32.83 ms` -> `44.73 ms`), `medium_cells` (`+12.2%`: `9.54 ms` -> `10.70 ms`), and `sync_medium_cells` (`+12.1%`: `9.67 ms` -> `10.84 ms`).
- **Historical Wayland matrix (`69e3241`):** Across `foot`, `alacritty`, `ghostty`, `kitty`, and `wezterm`, `smux` led on `cursor_motion`, `dense_cells`, `light_cells`, `medium_cells`, and `sync_medium_cells`; large-window `foot + smux` `dense_cells` gaps reflected outer-PTY backpressure (`HostStdout::flush` `writev`/`poll(POLLOUT)`) under per-cell 24-bit RGB SGR emission.
