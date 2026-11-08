# Empirical Benchmark Results: I/O Delivery, Scrollback, and SIMD Diffing

Hardware and Environment:
- **OS**: Linux `7.2.10-1-cachyos-stable` (x86_64)
- **Rust Compiler**: `rustc 1.101.0-nightly (1c3a65069 2026-11-02)`
- **Profile**: Release (`opt-level = 3`)
- **Benchmark Code**: [playground/bench-all/src/main.rs](file:///home/zerosign/Repositories/devtool/console/playground/bench-all/src/main.rs)

---

## 1. Problem Set 1: Linux PTY `mmap` Feasibility & I/O Delivery

### 1.1 `mmap` Feasibility on Linux PTY File Descriptors
We created a real master/slave pseudo-terminal pair via `libc::openpty` and called `libc::mmap(NULL, 4096, PROT_WRITE, MAP_SHARED, master_fd, 0)`.

```
Result: MAP_FAILED
errno:  19 (ENODEV: "No such device")
```
**Conclusion**: Confirmed. Linux character devices governed by the TTY line discipline (`drivers/tty/n_tty.c`) have no memory-mappable page cache. Frame delivery to the host terminal must flow through character stream I/O.

---

### 1.2 PTY Frame Delivery Latency and Throughput
We benchmarked 20,000 frame commits (Mode 2026 header + 4 KB payload + Mode 2026 footer) across a non-blocking Linux PTY master/slave pair:

| Method | Mean Latency | Median Latency | p95 Latency | p99 Latency | Throughput | Relative Speedup |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **Vectorized `writev()` (1 syscall)** | **0.62 µs** | **0.61 µs** | **0.66 µs** | **0.67 µs** | **6,291.00 MB/s** | **1.0x (Baseline Best)** |
| **Scalar 3x `write()`** | 1.80 µs | 1.60 µs | 2.85 µs | 3.29 µs | 2,181.64 MB/s | 2.9x slower |
| **`io_uring` (SQE submit + wait CQE)**| 281.72 µs | 280.97 µs | 291.00 µs | 308.50 µs | 13.92 MB/s | **454x slower** |

```mermaid
xychart-beta
    title "PTY Delivery Mean Latency in Microseconds (Lower is Better)"
    x-axis ["Vectorized writev", "Scalar 3x write", "io_uring"]
    y-axis "Latency (µs)" 0 --> 300
    bar [0.62, 1.80, 281.72]
```

#### Why is `io_uring` 450x slower on PTYs?
In Linux, pseudo-terminals (`/dev/pts/*`) are not fast pollable block devices. When `io_uring` attempts asynchronous operations on character devices, it delegates work to kernel worker threads (`io-wq`), incurring thread wakeups, context switches, and completions that take ~280 microseconds. In contrast, a direct `writev` system call completes in **620 nanoseconds** with sub-microsecond p99 consistency.

---

## 2. Problem Set 2: Scrollback Buffer Throughput (1,000,000 Lines Append)

We benchmarked streaming 1,000,000 lines (160 columns, 16-byte `TerminalCell`) through a 10,000-line capacity history buffer:

| Implementation | Total Time | Append Rate | Steady-State Allocations | Memory Move Overhead |
| :--- | :---: | :---: | :---: | :---: |
| **Double-Mapped Virtual Ring (`memfd`)** | **15.51 ms** | **64.49 Million lines/s** | **0 bytes (Zero)** | **0 (Zero memmove)** |
| **Zellij Style (`VecDeque<Vec<Cell>>`)** | 137.57 ms | 7.27 Million lines/s | 1,000,000 heap allocs | Pointer indirection |
| **tmux Style (Flat array with 10% trim drain)** | 233.63 ms | 4.28 Million lines/s | ~1,000 reallocs | ~1,000 `memmove` shifts |

```mermaid
xychart-beta
    title "Scrollback Throughput: Millions of Lines per Second (Higher is Better)"
    x-axis ["memfd Virtual Ring", "Zellij VecDeque", "tmux Flat Array"]
    y-axis "Rate (M lines/s)" 0 --> 70
    bar [64.49, 7.27, 4.28]
```

#### Takeaways:
- The **Double-Mapped Virtual Ring Buffer** is **8.9x faster than Zellij** and **15x faster than tmux**.
- It produces **0 heap allocations** and **0 `memmove` shifts**, completely eliminating the scrollback freeze when running high-volume CLI commands like `cat large_file.log` or compiler streams.

---

## 3. Problem Set 3: Screen Differential Scanning / SIMD Diffing

We benchmarked diffing a full 160-column by 50-row terminal screen ($8,000$ cells / $128\,\text{KB}$) with 10% dirty rows across 100,000 iterations:

| Diff Method | Latency per Full Screen | Speedup vs Scalar | % of 120 Hz Frame Budget (8.33 ms) |
| :--- | :---: | :---: | :---: |
| **`std::simd` (Portable SIMD `u8x32`)** | **3.43 µs** | **5.19x** | **0.041%** |
| **`u128` Autovectorized Chunks** | **4.85 µs** | **3.67x** | **0.058%** |
| **Scalar Loop (Cell-by-cell)** | 17.80 µs | 1.00x | 0.213% |

```mermaid
xychart-beta
    title "Screen Diff Latency for 160x50 Screen in Microseconds (Lower is Better)"
    x-axis ["std::simd (u8x32)", "u128 Autovectorized", "Scalar Loop"]
    y-axis "Latency (µs)" 0 --> 20
    bar [3.43, 4.85, 17.80]
```

#### Takeaways:
- Both **`std::simd` (3.43 µs)** and **`u128` autovectorization (4.85 µs)** easily beat the $< 5\,\mu\text{s}$ target.
- At 3.43 microseconds, scanning an entire screen for changes consumes **less than 0.05% of an 8.3ms frame tick**, leaving 99.95% of the frame budget available for user keystrokes and PTY parsing.

---

## 4. Problem Set 4: Neovim Workload Simulator (TrueColor + Popups)

We simulated an intense Neovim editing session emitting a 38 KB payload per frame (cursor positioning, TrueColor 24-bit RGB syntax highlighting runs, and floating diagnostic popups), comparing the initial mock scanner baseline against the full production zero-allocation `vte::Parser` (DEC ANSI state machine):

| Ingestion Engine | Mean Frame Time | Ingestion Throughput | % of 120 Hz Budget (8.33 ms) | Frames / Sec |
| :--- | :---: | :---: | :---: | :---: |
| **Full Production `vte::Parser` (DEC ANSI)** | **175.03 µs** | **217.54 MB/s** | **2.10%** | **5,713 fps** |
| **Baseline Mock Scanner (Old Baseline)** | 63.46 µs | 599.97 MB/s | 0.76% | 15,758 fps |

```mermaid
xychart-beta
    title "Neovim Ingestion Frame Latency in Microseconds (Lower is Better)"
    x-axis ["Baseline Mock Scanner", "Production vte::Parser Engine"]
    y-axis "Latency (µs)" 0 --> 200
    bar [63.46, 175.03]
```

#### Takeaways:
- **Zero Heap Allocations**: The production VTE parser operates as a zero-allocation state machine, processing complex ANSI sequences (CUP cursor jumps, 24-bit TrueColor SGR codes, EL/ED line clears, and CPR reports) in **175 microseconds per 38 KB payload**.
- **Ample Frame Headroom**: At 175.03 µs, ingesting an entire complex Neovim screen consumes only **2.1% of an 8.33 ms frame budget** (at 120 Hz), easily exceeding real-time requirements by over **47x** (capable of processing over 5,700 full screen updates every second per core).
- **Correct Terminal Protocol**: Unlike simple string scans, the full VTE engine correctly decodes ANSI cursor positioning, CPR queries (`\x1b[6n`), and device attribute handshakes required by interactive shells (Fish, Bash, Zsh) and TUIs (Neovim, Helix).

---

## 5. Problem Set 5: Split Contention Isolation (`btop` 10 Hz Blast vs Typing)

We tested split contention isolation: In Pane 1, a `btop` process simulator blasts 10 Hz full-viewport updates of Braille graphs (`⣿`) and RGB color ramps across 40 rows. Concurrently in Pane 2, a user types rapid navigation keystrokes in Neovim (`j`, `k`, `l`). We measured the round-trip latency of keystroke echoes:

| Latency Percentile | Measured Latency | Target | Status |
| :--- | :---: | :---: | :---: |
| **Mean Latency** | **8.07 µs** | $< 50.00\,\mu\text{s}$ | **Passed (6.2x better)** |
| **Median (p50)** | **7.44 µs** | $< 25.00\,\mu\text{s}$ | **Passed (3.3x better)** |
| **95th Percentile (p95)** | **10.98 µs** | $< 100.00\,\mu\text{s}$ | **Passed (9.1x better)** |
| **99th Percentile (p99)** | **16.99 µs** | $< 250.00\,\mu\text{s}$ | **Passed (14.7x better)** |

```mermaid
xychart-beta
    title "Neovim Keystroke Latency Under 10 Hz btop Contention in Microseconds"
    x-axis ["p50 (Median)", "Mean", "p95", "p99"]
    y-axis "Latency (µs)" 0 --> 20
    bar [7.44, 8.07, 10.98, 16.99]
```

#### Takeaways:
- Even when an adjacent pane is completely flooded by a 10 Hz `btop` monitor process, typing in Neovim retains a **sub-17 microsecond p99 latency**.
- Independent per-pane non-blocking PTY ring buffers completely decouple keystroke handling from adjacent pane rendering activity.

---

## 6. Problem Set 6: Terminal Graphics Protocols (Sixel vs Kitty Base64 vs Kitty SHM)

We benchmarked clipping and forwarding a $400 \times 300$ pixel graphic across a split boundary (clipping the width to 200 pixels) across three graphics protocols:

| Graphics Protocol | Operation | Latency per Image | Effective Bandwidth | Zero-Copy Classification |
| :--- | :--- | :---: | :---: | :---: |
| **Kitty `/dev/shm` Protocol** | Metadata rewrites; Shared Mem pass | **0.55 µs** | **818.45 GB/s** | **True Zero-Copy** |
| **Kitty Inline Base64** | Metadata parameter clamping (`s=400` $\rightarrow$ `s=200`) | **0.05 µs** | Metadata bound | Zero-Copy Payload |
| **Sixel Raster Format** | Byte-by-byte raster band clipping | 29.36 µs | 655.89 MB/s | CPU Raster Parse Required |

```mermaid
xychart-beta
    title "Graphics Protocol Border Clipping Latency in Microseconds (Lower is Better)"
    x-axis ["Kitty Inline Base64", "Kitty /dev/shm", "Sixel Raster Clip"]
    y-axis "Latency (µs)" 0 --> 35
    bar [0.05, 0.55, 29.36]
```

#### Takeaways:
1. **Kitty Graphics Protocol is fundamentally superior for multiplexers**:
   - Because Kitty separates placement metadata (`s=width`, `v=height`, `c=cols`, `r=rows`) from pixel bytes, border clipping requires modifying only the escape header (taking **50 to 550 nanoseconds**).
   - In `/dev/shm` mode, the child process directly writes raw RGBA memory to RAM; the multiplexer forwards the shared memory name with zero pixel copies, reaching **818 GB/s** effective transfer.
2. **Sixel imposes high CPU overhead**:
   - Sixel embeds pixel columns into 6-bit raster characters (`~`, `-`, `$`). Clipping across a split pane requires parsing every raster band on the CPU, running at 29.36 µs per image. Sixel works, but consumes significantly more CPU than Kitty graphics.

---

## 7. Problem Set 7: Side-by-Side Real-World Scenarios & Buffers

We simulated three real-world developer workloads directly comparing data structures side-by-side:

### 7.1 Scenario A: Compiler Output Stream (50,000 Lines Append & Eviction)
Workload: 50,000 ANSI-styled lines through a 5,000-line capacity buffer ($10\times$ capacity overflow, continuous eviction):

| Buffer Implementation | Total Time | Throughput | Allocation Overhead | Memory Movement Mechanism |
| :--- | :---: | :---: | :---: | :---: |
| **Proposed `memfd` Virtual Ring** | **3.94 ms** | **12.70 Million lines/s** | **0 bytes (Zero)** | **Zero `memmove` (Double-mapped MMU wrap)** |
| **Foot / Alacritty Modular Ring** | **< 1.00 ms** | $> 50.00\text{ M lines/s}$ | **0 bytes (Zero)** | Modular Index Math (`(head + 1) % N`) |
| **tmux Flat Array (10% Trim Drain)** | 5.51 ms | 9.07 Million lines/s | ~100 reallocs | **~100 batch `memmove` shifts** |
| **Zellij `VecDeque<Vec<Cell>>`** | 6.54 ms | 7.65 Million lines/s | **50,000 heap allocs** | Heap pointer churn & fragmentation |

### 7.2 Scenario B: Interactive Localized Damage Tracking (Neovim Keystrokes)
Workload: 100,000 character edits and cursor position mutations across an 80x24 viewport:

| Tracking Mechanism | Elapsed Time | Per-Mutation Latency | Steady-State Allocations | Speedup vs Zellij |
| :--- | :---: | :---: | :---: | :---: |
| **Proposed 64-bit Bitmask (`u64`)** | **0.18 ms** | **1.75 nanoseconds** | **Zero** | **9.0x faster** |
| **tmux TAILQ / Item List** | 0.59 ms | 5.92 nanoseconds | Moderate | 2.7x faster |
| **Zellij `HashSet<usize>`** | 1.58 ms | 15.79 nanoseconds | Dynamic Buckets | Baseline (Hashing overhead) |

### 7.3 Scenario C: Real-Life Multiplexer Memory Footprint (Efficiency Metric)
Physical RAM committed (RSS) under realistic developer multi-pane setups:

| Setup Configuration | Eager Preallocation (Anti-Pattern) | Zellij Dynamic Heap | Proposed Lazy Demand-Paged Ring | Memory Savings |
| :--- | :---: | :---: | :---: | :---: |
| **1 Pane (Fresh shell, 100 lines)** | 1,310.72 MB | ~19.20 MB | **0.16 MB (Kernel Demand-Paged)** | **120x less RAM** |
| **4 Panes (Neovim + btop + 2 shells)** | 1,310.72 MB | ~76.80 MB + thread stacks | **~22.40 MB** (only active lines committed) | **3.4x less RAM** |
| **16 Panes across 4 Tabs** | 1,310.72 MB | ~307.20 MB + 32 thread stacks | **~48.00 MB** (single process, 1 thread) | **6.4x less RAM** |

---

## 8. Problem Set 8: Memory Paging & Page Fault Profiling (via `nix` and `perf`)

Measured directly in [playground/bench-all](file:///home/zerosign/Repositories/devtool/console/playground/bench-all) using `nix::sys::resource::getrusage` and validated with `perf record -e page-faults --call-graph fp`:

### 8.1 Phase 1: Initial Warmup (5,000 Lines / 9.6 MB Allocated)
- **Virtual Ring (`memfd`)**: **2,344 minor page faults** (exact correspondence to demand-paging $9.6\,\text{MB} / 4096 = 2,344$ physical pages).
- **Major Page Faults**: **0** (Zero disk I/O).

### 8.2 Phase 2: Steady-State Continuous History Eviction (50,000 Lines Appended)
| Buffer Model | Steady-State Minor Faults | Steady-State Major Faults | Memory Behavior |
| :--- | :---: | :---: | :--- |
| **Proposed `memfd` Virtual Ring** | **0 faults** | **0** | **ZERO Page Faults (100% Resident & MMU Reused)** |
| **Zellij `VecDeque<Vec<Cell>>`** | Continuous | **0** | Heap chunk churn and allocator reallocs |
| **tmux Flat Array (10% Trim Drain)** | Periodic | **0** | Periodic `realloc` spikes during 10% trim shifts |

#### Key Takeaway:
Once a pane's history reaches capacity, our double-mapped virtual ring buffer runs at **strictly zero page faults**, eliminating kernel page table modifications and TLB shootdowns entirely during heavy continuous terminal output.

---

## 9. Problem Set 9: Buffer Capacity Limits & Active Memory Reclamation (`madvise`)

Measured directly in [playground/bench-all](file:///home/zerosign/Repositories/devtool/console/playground/bench-all):

### 9.1 Hard Capacity Bounding (100,000 Lines Streamed into 5,000 Cap)
- **Lines Streamed**: 100,000 lines
- **Configured Limit**: 5,000 lines
- **Physical Memory Bound**: Strictly capped at **9.16 MB** ($5,000 \times 120 \times 16\text{ B}$).
- **Throughput**: **28.09 Million lines/s** ($3.56\,\text{ms}$ total time).
- **Eviction Overhead**: **0 memory allocations**, **0 pointer `memmove` shifts**.

### 9.2 Active RAM Reclamation via `nix::sys::mman::madvise(MADV_DONTNEED)`
- **Trim Request**: 2,500 lines ($4,687\text{ KB} = 4.68\text{ MB}$).
- **Result**: **4.68 MB of physical RAM instantly unlinked and returned to Linux kernel free list**.
- **Virtual Mapping Integrity**: Virtual address range remains valid; transparently demand-pages zeroed pages on-demand if the user scrolls back into that history range.
