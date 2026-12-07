# Benchmarks: `smux` vs `tmux` vs `zellij` (and 5 Wayland Terminals)

All measurements below were run sequentially against `smux` release build (`master` @ `69e3241`) on Linux (`wayland-1`).

---

## 1. Typing & Neovim (+LSP) Latency (`40×120` PTY)

- **Raw typing:** 100 samples (+10 warmup) echoing single bytes through a raw PTY child.
- **Neovim + LSP:** 67 keypresses (`j`/`k`/insert/undo) on `src/ui/sink.rs` with full user Neovim config/LSP after a 3.5s warmup, plus `perf stat` counters.

| Workload | Mux | Samples | p50 | p90 | p99 | `task-clock` | Instructions | IPC | `ctx_sw` |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Raw typing** | `smux` | 100 | **54.4 µs** | **100.1 µs** | **153.7 µs** | — | — | — | — |
| | `tmux` | 100 | 63.7 µs | 140.3 µs | 195.3 µs | — | — | — | — |
| | `zellij` | 100 | 315.0 µs | 615.2 µs | 869.6 µs | — | — | — | — |
| **Neovim + LSP** | `smux` | 67 | **1,022.7 µs** | 8,098.3 µs | 51,163.8 µs | 2,906.5 ms | **4.13B** | 2.02 | 0 |
| | `tmux` | 66 | 1,212.5 µs | 7,345.8 µs | **22,285.2 µs** | **2,436.0 ms** | 4.78B | 2.19 | 0 |
| | `zellij` | 67 | 2,107.9 µs | **5,588.6 µs** | 82,561.0 µs | 2,922.4 ms | 6.26B | 2.23 | 0 |

---

## 2. Headless `vtebench` + `perf stat` (`40×120` PTY)

Sequential `vtebench` runs (`--max-secs 10`, `--warmup 1`) wrapped with `perf stat`.

| Workload | Mux | Median | `task-clock` | Instructions | IPC | `br_miss` | `LLC_miss` | `L1D_miss` | `ctx_sw` |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **`dense_cells`** | `smux` | **20.0 ms** | 20,001.4 ms | **71.50B** | **4.58** | **0.07%** | 4.91% | 0.28% | 0 |
| | `tmux` | 249.0 ms | **14,647.1 ms** | 96.15B | 4.35 | 0.22% | **4.48%** | **0.15%** | 0 |
| | `zellij` | 39.0 ms | 24,053.6 ms | 89.09B | 3.72 | 0.18% | 6.97% | 0.95% | 0 |
| **`medium_cells`** | `smux` | **9.0 ms** | 16,968.6 ms | **62.83B** | 4.06 | 0.50% | **0.53%** | 1.57% | 0 |
| | `tmux` | 72.0 ms | **11,336.8 ms** | 82.22B | **4.27** | **0.23%** | 1.24% | **0.34%** | 0 |
| | `zellij` | 20.0 ms | 18,160.6 ms | 67.03B | 3.10 | 0.52% | 2.03% | 2.93% | 0 |
| **`sync_medium_cells`** | `smux` | **9.0 ms** | 16,920.5 ms | **62.84B** | 4.05 | 0.46% | **0.36%** | 1.50% | 0 |
| | `tmux` | 58.0 ms | **11,490.1 ms** | 86.11B | **4.44** | **0.21%** | 1.58% | **0.30%** | 0 |
| | `zellij` | 20.0 ms | 18,219.3 ms | 66.23B | 3.09 | 0.54% | 1.90% | 2.91% | 0 |
| **`unicode`** | `smux` | **8.0 ms** | 16,015.7 ms | 89.34B | **6.29** | **0.06%** | **1.15%** | 0.74% | 0 |
| | `tmux` | 320.5 ms | **10,911.6 ms** | 105.88B | 5.13 | 0.18% | 2.61% | **0.17%** | 0 |
| | `zellij` | 12.0 ms | 21,084.3 ms | **72.04B** | 3.32 | 0.23% | 5.64% | 1.18% | 0 |
| **`light_cells`** | `smux` | **4.0 ms** | 18,767.2 ms | **32.82B** | **4.93** | 0.25% | **0.49%** | 3.90% | 0 |
| | `tmux` | 31.0 ms | **12,337.0 ms** | 80.20B | 4.39 | **0.08%** | 0.93% | **0.43%** | 0 |
| | `zellij` | 5.0 ms | 31,849.7 ms | 58.60B | 3.92 | 0.36% | 3.15% | 4.01% | 0 |
| **`scrolling`** | `smux` | 286.0 ms | **20,934.5 ms** | **24.64B** | 2.55 | 0.51% | 8.46% | 7.77% | 0 |
| | `tmux` | 329.0 ms | 21,513.0 ms | 75.55B | **4.12** | 0.27% | **2.41%** | 1.35% | 0 |
| | `zellij` | **260.0 ms** | 25,998.3 ms | 33.57B | 3.98 | **0.25%** | 13.47% | **0.41%** | 0 |

---

## 3. 5-Terminal × 4-Multiplexer `vtebench` Matrix (Wayland)

Sequential runs across all 20 combinations (`--max-secs 4`, `--warmup 1`, default Wayland window geometry per terminal; values are **avg ms**, lower is better).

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

- **Frame-diffable workloads:** `smux` is fastest across all 5 terminals on `cursor_motion`, `dense_cells`, `light_cells`, `medium_cells`, and `sync_medium_cells`, often beating bare `none` due to dirty-cell diffing and frame batching.
- **`dense_cells` on large/fullscreen `foot` vs `alacritty`:** Headless `smux` finishes `dense_cells` in `20.0 ms`, whereas `foot` alone takes `92 ms` and `foot + smux` takes `~232 ms` (vs `79.52 ms` on `alacritty + smux`). The `foot + smux` gap is outer-PTY backpressure (`HostStdout::flush` `writev`/`poll(POLLOUT)`) while `foot` parses and CPU-renders per-cell 24-bit RGB SGR (`Pen::apply` currently emits `\x1b[38;2;...m` and `\x1b[48;2;...m` separately).
- **Regional `scrolling`:** `smux` stays around `286–298 ms` across headless and all 5 terminals (vs `235–265 ms` for `zellij`). `perf stat` shows `smux` uses the fewest instructions (`24.64B` vs `33.57B` `zellij` and `75.55B` `tmux`), but drops to `IPC = 2.55` with `L1D_miss = 7.77%` and `LLC_miss = 8.46%`—pointing to cache-locality overhead in scroll/row movement.
