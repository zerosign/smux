# 61. Lag & Throughput Regression Tracking — Inventory, Gaps, and Pipeline

> Goal: turn the existing *comparison* benchmarks into a *regression gate*: every commit can be checked with one command, regressions attribute to a commit, and thresholds live in machine-readable form instead of prose tables.

---

## 1. Inventory: What Already Exists

### 1.1 Harnesses (`smux/benchmarks/`)

| Script | Purpose | Workloads | Metrics | Output |
|---|---|---|---|---|
| `run_benchmarks.py` | `smux` vs `tmux` record/replay head-to-head | `neovim-replay` (5.23 MB asciicast via `play_cast.py`), `neovim-live` (scripted key sequence), `multipane` (replay + `journalctl` contention) | wall, **ingestion MB/s**, **bytes rendered** to host PTY, peak RSS, binary size, full `perf stat` PMU set (task-clock, cycles, instructions, IPC, ctx-switches, page-faults, branch-miss %, cache misses) | TXT report per run + **appends `results/benchmark_metrics.csv` (committed to git)** |
| `bench_event_loop.py` | **A/B between two binaries** (`--base` / `--opt`), median of N — the natural "optimization checkpoint" tool | `idle_wakeups` (1.5 s), `flood_ctrl_c` (yes-flood + Ctrl+C), `static_tab_tui` (2 000 single-row updates) | wall, task-clock, ctx-switches, cycles, instructions, branches, page-faults, **`ctrl_c_sec` reaction** | **print-only, not persisted** |
| `bench_3way.py` | ecosystem parity vs installed `tmux`/`zellij`; interleaved rotated rounds + warmup (noise-aware by design) | + `typing_latency` (100 keys), `neovim_lsp_interactive`, `neovim_scroll` (30×Ctrl+D/U), `scrollback_wheel` (10k lines + wheel) | **min/p50/p90/p99 typing latency (µs)**, key-response latency in real TUIs, bytes rendered, PMU | **print-only** |
| `play_cast.py` + `fixtures/neovim-session.cast` | deterministic replay driver — the workload atom | — | — | — |

### 1.2 Supporting infrastructure

- **`vtebench`** (`console/vtebench`): external parser-throughput suite; methodology + results in docs 44/45. Great for isolating VTE-ingestion regressions from multiplexer loop effects.
- **`playground/bench-all`**: component-level synthetic benches (`lifecycle.rs`, `calloop_mux.rs`) from the design phase.
- **`[profile.profiling]`** in `.cargo/config.toml` / `Cargo.toml`: frame pointers + line-tables for the `perf record` workflows documented in docs 21/46/51.
- **Recorded baselines as knowledge**: docs 49 (methodology), **docs 58 (metric definitions + current recorded numbers** — e.g. typing P50 ≈ 123 µs, ascii_flood wall 0.746 s, idle task-clock 6.88 ms — **but in prose tables, not machine-readable**).
- **Release build path**: `PKGBUILD` (`-Z build-std`, fat LTO, `target-cpu=native`) — measured binary must be built like this or numbers are not comparable.

### 1.3 What is NOT there yet

- No `[[bench]]` / `criterion` / `divan` microbenches inside the crate — parser/renderer hot paths are only observable through end-to-end wall/PTY measurements (noisy: PTY buffers, child processes, scheduler dominate deltas < ~10 %).
- No CI workflows at all (remote `github.com/zerosign/smux` exists, no `.github/`).
- No threshold/baseline file, no exit-code contract, no commit attribution on results.

---

## 2. Gap Analysis Against "Regression Tracking"

| # | Gap | Consequence today |
|---|---|---|
| G1 | **No machine-readable budget**: baselines live in docs 58 prose | A run cannot be automatically judged pass/fail |
| G2 | **No commit attribution**: CSV lacks `commit`, `dirty`, build metadata | Can't tell which commit moved a metric; history rows are anecdotal |
| G3 | **No gate command**: scripts print comparisons for humans | No `git bisect run`-able check, no hook-able check |
| G4 | **Three harnesses, one persistence path**: only `run_benchmarks.py` writes CSV | Typing-latency and idle trends are not historically recorded |
| G5 | **No in-process microbenches** | Hot-path regressions (SIMD ASCII fill, diff scan) buried under E2E noise |
| G6 | **No environment fingerprint** | CPU model/governor/kernel silently invalidate comparisons |
| G7 | **No CI policy** | Either nobody runs it, or it runs on hosted runners that can't do PMU/latency honestly |
| G8 | **Baseline currency**: gate needs a blessed baseline recorded from a clean tree; current working tree has uncommitted changes | First baseline must be pinned to a tagged commit |

---

## 3. Proposed Pipeline

Design constraints kept from the project's own principles: single box measurements (foot/Linux, PMU available), zero daemons, results travel with the repo (CSV already committed), efficiency first — the pipeline is a thin layer over the existing harnesses, not a rewrite.

### Phase 1 — Shared substrate + attribution (`benchmarks/bench_common.py`)
- Extract the duplicated `set_winsize` / `parse_perf` / PTY-drain helpers; make all three harnesses import it.
- Extend the CSV row schema (one canonical file `results/benchmark_metrics.csv`, plus `harness` column):
  `run_id, timestamp, commit, dirty, harness, workload, target, cpu_model, kernel, rustc, build_profile, samples, <metric>…`
- `build_profile` ∈ {`release`, `pkgbuild-build-std`, `profiling`} — cross-profile comparisons are forbidden by the gate.

### Phase 2 — `benchmarks/baseline.json` (G1)
Committed, human-promoted budgets. Seed values from docs 58 + current CSV:

```json
{
  "typing_latency_us.p50":          { "target": 160,   "direction": "max", "tol_pct": 15 },
  "typing_latency_us.p99":          { "target": 420,   "direction": "max", "tol_pct": 20 },
  "idle_wakeups.task_clock_ms":     { "target": 7.0,   "direction": "max", "tol_pct": 25 },
  "idle_wakeups.context_switches":  { "target": 120,   "direction": "max", "tol_pct": 30 },
  "ascii_flood.wall_sec":           { "target": 0.75,  "direction": "max", "tol_pct": 10 },
  "ascii_flood.bytes_rendered":     { "target": 9000,  "direction": "max", "tol_pct": 25 },
  "neovim_replay.throughput_mb_s":  { "target": 27.0,  "direction": "min", "tol_pct": 10 },
  "flood_ctrl_c.ctrl_c_sec":        { "target": 0.010, "direction": "max", "tol_pct": 30 },
  "ipc":                            { "target": 2.2,   "direction": "min", "tol_pct": 10 }
}
```

Rationale per metric choice: the two user-visible currencies are **lag** (typing/scroll P50–P99, Ctrl+C reaction) and **throughput** (replay MB/s, flood wall); `bytes_rendered` guards the *diffing efficiency* pillar directly (a diff bug shows up here before wall-time); `ipc`/`branch_miss` guard micro-architectural quality cheaply. Wall alone is never gated (governor/noise); it is recorded, cycles/task-clock are the gate for CPU cost.

### Phase 3 — `benchmarks/regression_check.py` (G3, G4) — the one command
```
regression_check.py --suite quick  [--binary …] [--runs 3]   # exit 0/1, bisect-able
regression_check.py --suite full
regression_check.py --record  --note "baseline for v0.1.0"   # promotes medians → baseline.json
```
- **quick** (~2–3 min): `typing_latency` (100 keys), `idle_wakeups`, `ascii_flood`, `static_tab_tui`. Median-of-3 internally, per-metric PASS/FAIL table vs `baseline.json`, deltas vs *previous CSV rows*, non-zero exit on breach.
- **full** (~15 min): + `neovim-replay`, `multipane`, `neovim_scroll`, `scrollback_wheel`, `flood_ctrl_c`.
- 3-way vs installed `tmux`/`zellij` runs in **informational mode only** — external versions drift (G7 policy), so they trend but never gate.
- `git bisect run python3 benchmarks/regression_check.py --suite quick` works by construction because the only contract is the exit code.
- Reuses harness functions via `bench_common`; no new measurement physics.

### Phase 4 — Cadence & storage
- **Pre-push hook** (`core.hooksPath=.githooks`, committed): builds release binary, runs `--suite quick`, appends CSV. Fast enough to never skip; failure blocks push unless `--no-verify`.
- **Weekly full run**: results committed under `results/` (the pattern already established); docs 58 tables refreshed from CSV, not hand-copied.
- **Environment fingerprint at run time**: refuse gate if governor ≠ `performance`, or a background CPU hog is detected; record `cpu_model`/`kernel`/`rustc` (G6). Document: `taskset -c` pinning optional but consistent across a bisect session.

### Phase 5 — In-process microbenches (G5): the sensitive layer
- Add `divan` (dev-dependency; stable-friendly, no nightly needed) with `[[bench]]`:
  - `print_ascii_run_4mb` (SIMD fill path — the exact path doc 60 must not slow down),
  - `diff_and_render_rows_200x50_full_damage` + `…_zero_damage`,
  - `vs16_promotion_path` (before/after cost of the FE0F guard),
  - `scroll_up_one_line`, `wide_row_fallback`.
- These run anywhere (including hosted CI), are µs-scale, order-of-magnitude less noisy, and catch hot-path regressions *before* they surface in E2E lag.
- Trade-off noted: `divan` vs `criterion` — divan chosen for zero nightly and lighter code; if avoiding the dev-dep entirely, `cargo test --release` timing asserts are the fallback (weaker statistics, zero deps).

### Phase 6 — CI policy (G7)
GitHub Actions on `zerosign/smux`, deliberately split:
- **Hosted runner (cheap, deterministic)**: `cargo test`, `cargo clippy`, **Phase-5 microbenches with relative PR-vs-base thresholds (±5 %)**. No PMU, no wall-latency promises.
- **Local box (the only honest latency/PMU environment)**: pre-push quick suite + weekly full suite. A self-hosted runner can host the same scripts later; until then a scheduled reminder suffices.

---

## 4. What This Buys the Doc-60 (VS16) Work — Concrete Guardrails

The "zero latency impact on standard 7-bit ASCII fast paths" line in doc 59 §4 becomes checkable:

1. `print_ascii_run_4mb` microbench within ±2 % (promotion logic lives *after* the fast-path early-return; any regression means the fast-path predicate got polluted).
2. `typing_latency p50/p99` budgets unchanged.
3. `ascii_flood.bytes_rendered` unchanged (promotion must not change pure-ASCII output bytes).
4. New flood workload for doc 60 follow-up: an **emoji-rich fixture** (e.g. opencode-style output with `⚠️`/keycaps, replayed via `play_cast.py` pattern) gating `wall` + `bytes_rendered` so the *fixed* path also has a trend line.

---

## 5. Sequencing & Ownership

| Step | Artifact | Reuses | New code |
|---|---|---|---|
| 1 | `bench_common.py` + schema bump | all 3 harnesses' internals | ~120 lines |
| 2 | `baseline.json` | docs 58 numbers | data only |
| 3 | `regression_check.py` | steps 1–2, harness fns | ~150 lines |
| 4 | `.githooks/pre-push` + enablement doc | step 3 | ~10 lines |
| 5 | `benches/*.rs` + `[[bench]]` | `pub` internals (may need small `#[cfg(feature="bench")]` visibility, e.g. exposing `PaneGrid`/`diff_and_render_rows` to benches — contract note: benches consume the same public APIs doc 60's helpers will define) | dev-dep + ~200 lines |
| 6 | `.github/workflows/ci.yml` | step 5 | YAML only |

Prerequisite: pin the first baseline to a **clean committed tree** (`--record` after committing current WIP), tag it, and reference the tag in `baseline.json`.
