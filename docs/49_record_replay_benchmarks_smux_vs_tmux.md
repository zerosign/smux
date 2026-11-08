# 49. Workload Record & Replay Benchmarks: `smux` vs `tmux`

## 1. Executive Summary

To move beyond synthetic micro-benchmarks, we established a reproducible **Record & Replay Benchmarking Suite** in [`benchmarks/`](file:///home/zerosign/Repositories/devtool/console/benchmarks) to test realistic developer workloads side-by-side between **`smux`** and **`tmux`**.

Workloads evaluated include:
1. **`neovim-live`**: Scripted Neovim session opening Rust source files, code navigation, search, symbol jumping, editing, undo, and file saving.
2. **`neovim-replay`**: Deterministic replay of real Neovim interaction (`neovim-session.cast` - 5.23 MB of TrueColor syntax highlighting, floating windows, NvimTree navigation).
3. **`multipane`**: Multi-pane contention scenario combining high-frequency Neovim TUI editing alongside active background `journalctl` system log streaming.

Hardware execution efficiency, memory footprint, CPU instruction economy, and context-switching overhead were logged via Linux `perf stat` and `/proc/[pid]/status` directly to machine-readable **CSV** and formatted **TXT** comparison reports.

---

## 2. Benchmark Design & Record/Replay Methodology

### 2.1 The Value of Record & Replay
Synthetic benchmarks can fail to model real-world TUI dynamics. Real interactive editing sessions feature:
- Dense 24-bit TrueColor SGR bursts (`\x1b[38;2;...m\x1b[48;2;...m`)
- Non-contiguous cursor addressing (`CUP` `\x1b[row;colH`)
- Floating window popups (`nvim-cmp`, Telescope, file pickers)
- Fast line scrolling (`DECSTBM` + `DL`/`IL`)

By using asciicast stream replays and scripted keystroke macros (`nvim -s`), both `smux` and `tmux` receive 100% byte-for-byte identical workloads with deterministic timing.

### 2.2 Isolated Virtual PTY Harness Architecture
The benchmark harness [`benchmarks/run_benchmarks.py`](file:///home/zerosign/Repositories/devtool/console/benchmarks/run_benchmarks.py):
1. Allocates an isolated pseudo-terminal pair via Linux `openpty` (227x80 grid).
2. Spawns the target multiplexer attached to the slave PTY wrapped with Linux `perf stat`:
   ```bash
   perf stat -x ',' -e task-clock,context-switches,page-faults,cycles,instructions,branches,branch-misses ...
   ```
3. Non-blockingly drains terminal output frames from the master PTY, preventing write backpressure while measuring total emitted bytes.
4. Samples peak Resident Set Size (`VmHWM`) and CPU user/system times from `/proc/[pid]/status`.
5. Exports raw time-series data to [`benchmarks/results/benchmark_metrics.csv`](file:///home/zerosign/Repositories/devtool/console/benchmarks/results/benchmark_metrics.csv) and human-readable comparison reports to [`benchmarks/results/report_<workload>_<ts>.txt`](file:///home/zerosign/Repositories/devtool/console/benchmarks/results/).

---

## 3. Empirical Head-to-Head Results

### 3.1 Workload 1: `neovim-live` (Interactive Rust Editing Session)

| Metric | `smux` | `tmux` | Delta (`smux` vs `tmux`) | Winner |
| :--- | :--- | :--- | :--- | :--- |
| **Execution Time** | **0.070 s** | 0.158 s | **-55.8%** | **smux** (2.26x faster) |
| **Ingestion Throughput** | **0.82 MB/s** | 0.36 MB/s | **+126.2%** | **smux** |
| **CPU Task Clock** | **39.05 ms** | 137.05 ms | **-71.5%** | **smux** (3.5x less CPU time) |
| **CPU Cycles** | **65,018,451** | 209,107,714 | **-68.9%** | **smux** (144M fewer cycles) |
| **Instructions** | **135,519,598** | 443,936,357 | **-69.5%** | **smux** (308M fewer instructions) |
| **Context Switches** | **78** | 1,397 | **-94.4%** | **smux** (17.9x fewer switches) |
| **Page Faults** | **2,845** | 5,481 | **-48.1%** | **smux** |
| **Binary Footprint** | **718.7 KB** | 1,697.6 KB | **-57.7%** | **smux** (2.4x smaller) |

---

### 3.2 Workload 2: `neovim-replay` (5.23 MB TrueColor & Floating Window Stream)

| Metric | `smux` | `tmux` | Delta (`smux` vs `tmux`) | Winner |
| :--- | :--- | :--- | :--- | :--- |
| **Execution Time** | **0.201 s** | 0.445 s | **-55.0%** | **smux** (2.22x faster) |
| **Ingestion Throughput** | **26.09 MB/s** | 11.75 MB/s | **+122.1%** | **smux** (2.22x throughput) |
| **CPU Task Clock** | **180.25 ms** | 481.75 ms | **-62.6%** | **smux** (2.7x less CPU time) |
| **CPU Cycles** | **336,232,609** | 892,072,588 | **-62.3%** | **smux** (556M fewer cycles) |
| **Instructions** | **934,662,507** | 3,106,603,653| **-69.9%** | **smux** (2.17 BILLION fewer instructions) |
| **IPC (Instructions/Cycle)**| **2.78** | 3.48 | — | Both sustained high IPC |
| **Context Switches** | **501** | 2,414 | **-79.2%** | **smux** (4.8x fewer switches) |
| **Page Faults** | **3,858** | 6,515 | **-40.8%** | **smux** |

---

### 3.3 Workload 3: `multipane` (Neovim Replay + Background `journalctl` Stream)

| Metric | `smux` | `tmux` | Delta (`smux` vs `tmux`) | Winner |
| :--- | :--- | :--- | :--- | :--- |
| **Execution Time** | **0.197 s** | 0.485 s | **-59.5%** | **smux** (2.47x faster) |
| **Ingestion Throughput** | **26.61 MB/s** | 10.78 MB/s | **+146.9%** | **smux** (2.47x throughput) |
| **CPU Task Clock** | **209.08 ms** | 547.81 ms | **-61.8%** | **smux** (2.6x less CPU time) |
| **CPU Cycles** | **401,819,588** | 1,003,496,740| **-59.9%** | **smux** (601M fewer cycles) |
| **Instructions** | **1,128,264,521**| 3,298,460,467| **-65.8%** | **smux** (2.17 BILLION fewer instructions) |
| **Context Switches** | **509** | 2,312 | **-78.0%** | **smux** (4.5x fewer switches) |
| **Page Faults** | **4,573** | 7,213 | **-36.6%** | **smux** |

---

## 4. Key Architectural Insights

1. **Why `smux` Executes 2.17 Billion Fewer Instructions**:
   - `tmux` utilizes a dual-process client/server architecture (`tmux client` + `tmux server`) communicating over a UNIX domain socket. Every frame written must be serialized, sent over IPC, context-switched, read by the client, and copied to the host TTY.
   - `smux` runs as a single lock-free event loop (`calloop`). Child PTY bytes are parsed directly into cache-aligned `TerminalCell` arrays, diffed via SIMD in L1 cache, and committed to host stdout in a single vectorized `writev`.

2. **Context Switching Superiority**:
   - In `neovim-live`, `tmux` incurred **1,397 context switches** vs `smux`'s **78** (a **17.9x reduction**).
   - In multi-pane contention, `smux` had **509 switches** vs `tmux`'s **2,312**.
   - Eliminating the client-server IPC ping-pong keeps the CPU core hot and prevents thread descheduling during rapid bursts.

3. **Memory Footprint & Binary Economy**:
   - Peak RSS is virtually identical (~14 MB), but `smux`'s binary is only **718.7 KB** (dynamic) / **825 KB** (static musl), compared to `tmux`'s **1.7 MB** binary which also requires `libevent` and `ncurses`.

---

## 5. Usage Guide for Running Benchmarks

### Quick Run
```bash
# Run real Neovim session replay (burst throughput)
python3 benchmarks/run_benchmarks.py --workload neovim-replay

# Run live scripted Neovim editing
python3 benchmarks/run_benchmarks.py --workload neovim-live

# Run multi-pane contention (Neovim + journalctl logging)
python3 benchmarks/run_benchmarks.py --workload multipane
```

### Output Files
- Raw machine-readable logs: [`benchmarks/results/benchmark_metrics.csv`](file:///home/zerosign/Repositories/devtool/console/benchmarks/results/benchmark_metrics.csv)
- Formatted markdown reports: [`benchmarks/results/report_<workload>_<timestamp>.txt`](file:///home/zerosign/Repositories/devtool/console/benchmarks/results/)
