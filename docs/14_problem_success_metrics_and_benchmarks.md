# Problem Sets, Success Metrics, and Empirical Benchmark Design

To scientifically evaluate our architectural hypotheses, this document outlines the exact problem sets, measurable success metrics, and minimum viable test implementations for **rendering I/O mechanisms**, **virtual circular scrollback buffers**, and **SIMD differential screen scanning**.

---

## 1. Problem Set 1: Rendering I/O Delivery (`mmap` vs. `writev` vs. `write` vs. `io_uring`)

### The Hypotheses
1. Calling `mmap` directly on a Linux PTY descriptor will fail immediately with `-ENODEV` because character devices backed by `n_tty.c` do not have an addressable page cache.
2. For frame delivery of small, atomic batches at 120 Hz (DEC Mode 2026 header + composed diff spans + DEC Mode 2026 footer, 4 KB–32 KB), `writev` will have lower latency and lower jitter than `io_uring` due to the lack of submission/completion ring management overhead and kernel worker handoffs.

### Success Metrics
| Metric | Target / Expected Threshold | Rationale |
| :--- | :--- | :--- |
| **`mmap` Feasibility** | Return `-ENODEV` (Error 19) | Validates that user-space PTY output must flow through TTY line discipline stream buffers. |
| **Mean Frame Latency** | $< 2.0\,\mu\text{s}$ (microseconds) | Sub-microsecond frame commit into the kernel PTY buffer. |
| **p99 Latency / Jitter** | $< 5.0\,\mu\text{s}$ | Jitter-free frame pacing without kernel worker thread scheduling spikes. |
| **Throughput (MB/s)** | $> 500\,\text{MB/s}$ across PTY pair | Capable of saturating terminal emulator ingestion without backpressure bottlenecks. |
| **Syscall Economy** | Exactly 1 syscall per frame | Eliminates multiple `write()` transitions for header, content, and footer. |

---

## 2. Problem Set 2: Scrollback Buffer Management (`memfd` Virtual Ring vs. `VecDeque` vs. `memmove`)

### The Hypotheses
1. The **Double-Mapped Virtual Ring Buffer** (`memfd_create` + 2x `mmap`) will achieve $O(1)$ zero-copy wrapping without any `memmove` or branching across buffer boundaries.
2. tmux's pattern (shifting flat pointer arrays with `memmove` on 10% history trimming) will exhibit high p99 latency spikes.
3. Zellij's pattern (`VecDeque<Vec<Cell>>`) will suffer from pointer chasing, allocation overhead, and cache misses.

### Success Metrics
| Metric | Target / Expected Threshold | Rationale |
| :--- | :--- | :--- |
| **Throughput (Lines/sec)**| $> 50,000,000\text{ lines/s}$ | Continuous streaming of compiler logs and CLI text without CPU exhaustion. |
| **Steady-State Allocations**| **0 bytes / 0 allocations** | No heap churn, garbage collection, or memory fragmentation during scrolling. |
| **Wrap Latency Cliff** | **0% slowdown at boundary** | Memory wrapping is handled invisibly by MMU page tables; no latency spike at capacity. |

---

## 3. Problem Set 3: Screen Differential Scanning / SIMD Diffing

### The Hypotheses
1. Using **`std::simd`** (Portable SIMD) or **`u128` chunk autovectorization** will diff a full 160x50 terminal screen ($8,000$ cells / $128\,\text{KB}$) in **under 5 microseconds**.
2. Scalar naive byte-by-byte comparison will be 4x–8x slower and incur higher branch misprediction penalties.

### Success Metrics
| Metric | Target / Expected Threshold | Rationale |
| :--- | :--- | :--- |
| **Full Screen Diff Latency**| $< 5.0\,\mu\text{s}$ for 160x50 screen | Must consume less than 0.1% of the 8.3ms (120 Hz) frame budget. |
| **Clean Screen Fast-Path** | $< 1.0\,\mu\text{s}$ when 0% dirty | Instant rejection of unmodified lines. |
| **SIMD Speedup Ratio** | $\ge 4.0\times$ faster than scalar | Measurable benefit from 256-bit AVX2 vector registers. |

---

## 4. Minimum Viable Benchmark Suite Design

The benchmark suite in `playground/bench-all` tests:
1. **`test_mmap_pty`**: Opens a real Linux PTY pair via `libc::openpty` and attempts `libc::mmap`, logging the exact return code and `errno`.
2. **`bench_io_mechanisms`**: Measures 100,000 iterations of writing a realistic composed frame (`\x1b[?2026h` + ANSI payload + `\x1b[?2026l`) across a Linux PTY master/slave pair using:
   - Scalar `write()`
   - Vectorized `writev()`
   - Asynchronous `io_uring` (submit SQE + wait CQE)
3. **`bench_ring_buffers`**: Measures inserting 1,000,000 lines into a 10,000-line history buffer using:
   - Double-mapped virtual ring buffer (`memfd_create`)
   - `VecDeque<Vec<Cell>>` (Zellij approach)
   - Flat slice shifting with `copy_within` / `memmove` (tmux approach)
4. **`bench_simd_diff`**: Measures time to scan and diff 160x50 screens with:
   - Scalar loop
   - `u128` autovectorized loop
   - `std::simd` (Portable SIMD)
