# Benchmarks & Profiling (`benchmarks/`)

## Harnesses

| Script | Purpose |
| :--- | :--- |
| `bench_vtebench_ab.py` | A/B regression gate running `vtebench` inside `--base` vs `--opt` `smux` binaries (median/mean/p90 + PASS/FAIL verdict against `--threshold`) |
| `bench_event_loop.py` | A/B event-loop micro-workloads: `idle_wakeups`, `flood_ctrl_c` (preemption latency), `static_tab_tui`, `typing_latency`, and `neovim_lsp_interactive` |
| `bench_3way.py` | Head-to-head comparison of `smux` vs `tmux` vs `zellij` |
| `bench_terminals.py` | Sandboxed 5-terminal × 4-mux Wayland `vtebench` matrix (`foot`, `alacritty`, `ghostty`, `kitty`, `wezterm`) at normalized `40×120` geometry |
| `run_benchmarks.py` | Record/replay Neovim & multipane workloads (`play_cast.py` + `fixtures/neovim-session.cast`) with `perf stat` and `/proc` telemetry |

## Running A/B Verification

```bash
cargo build --release
python3 benchmarks/bench_vtebench_ab.py \
  --base /usr/bin/smux \
  --opt target/release/smux \
  --runs 3 --max-secs 3 --warmup 1
```

## Hardware & Memory Profiling

With `perf_event_paranoid <= 2`, `perf stat` and `heaptrack` can be run directly around `smux` driving `vtebench` `dense_cells` to inspect IPC, branch misses, `L1-dcache` miss rates, and heap allocation rates, alongside `objdump -d` to verify AVX2 (`%ymm`) / SSE2 (`%xmm`) codegen in `scan_ascii_run_avx2` and `find_next_diff_col_avx2`.
