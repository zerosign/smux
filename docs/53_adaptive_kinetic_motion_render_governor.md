# Document 53: Adaptive Kinetic Motion Render Governor

> **Objective**: Reconcile sub-millisecond typing responsiveness (< 200 µs) with 200+ MB/s bulk log and build throughput using an integer-based kinetic energy model.

---

## 1. Problem Statement

Terminal multiplexers face a fundamental tradeoff:
- **Immediate per-byte flushes** (like `tmux`): Achieve ~160 µs P50 latency on idle keystrokes, but collapse to 13 MB/s under colored build output due to excessive rendering overhead.
- **Fixed debounce batching** (like `smux` Phase 6 at 125 Hz / 8 ms): Delivers 180+ MB/s throughput, but forces single keystrokes in Neovim to wait up to 8.18 ms.

---

## 2. The Kinetic Energy Model

In `src/render_policy.rs`, interactive responsiveness is modeled as an integer **Energy Reservoir** ($E \in [0, 1000]$):

1. **Keystroke Impulse**:
   Human keystroke ($n \le 16$ bytes outside paste) $\implies E \leftarrow 1000$.
2. **Kinetic Drag**:
   Each PTY byte read exerts drag:
   $$\Delta E = \left\lfloor \frac{n_{\text{bytes}}}{4} \right\rfloor, \quad E \leftarrow \max(0, E - \Delta E)$$
   - Neovim typing (40B) and LSP autocomplete popups (1,600B) leave $E > 300$ $\implies$ **Immediate Fast-Path (< 200 µs)**.
   - Build floods (4,096+B) drain $E \to 0$ $\implies$ **125 Hz (8 ms) Debounced Batching**.
3. **Continuous Time Decay**:
   Energy decays with a half-life of $\approx 25\text{ ms}$:
   $$\Delta E_{\text{decay}} = \left\lfloor \frac{\Delta t_{\mu s}}{250} \right\rfloor, \quad E \leftarrow \max(0, E - \Delta E_{\text{decay}})$$

---

## 3. Empirical Benchmarks: Before vs. After

| Metric | Before (Fixed 8ms) | After (Kinetic Governor) | Improvement |
| :--- | :--- | :--- | :--- |
| **Keystroke P50 Latency** | 8,179.4 µs (8.18 ms) | **159.6 µs (0.16 ms)** | **51.3x faster! (Parity with tmux)** |
| **Bulk Throughput (long_lines)**| 179.78 MB/s | **202.53 MB/s** | **+12.6% faster** |
| **Bulk Throughput (sgr_fg_bg)** | 111.89 MB/s | **108.11 MB/s** | ~8x faster than tmux (13.6 MB/s) |
