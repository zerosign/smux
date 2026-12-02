# High-Performance Terminal Multiplexer Architecture & Research Notes

Comprehensive research notes, codebase analyses, and architectural blueprints for building an ultra-fast, clientless, sessionless terminal multiplexer strictly for **splits and tabs** on **Linux**, optimized for **foot**.

---

## Host Terminal Pairing: `foot` vs GPU Terminals (`rio`)

For Linux/Wayland coding workflows (Neovim + LSP + `Niri` / `srun`), **`foot` is technically the stronger pairing with `smux`**:

- **Damage-Driven Synergy**: `smux` already performs differential double-buffering (`std::simd`), `JUMP_COST_THRESHOLD` coalescing, and `ECH` blank compression, sending only changed cells to the host terminal. `foot` uses Wayland damage-rect tracking (`pixman`/`fcft`) to rasterize only changed glyph rectangles, avoiding GPU command-encoder / Vulkan swapchain overhead on small LSP popup and single-line updates.
- **Latency & Footprint**: `foot` (~15–30 MB RSS, minimal input-to-`wl_surface.commit` latency) pairs with `smux`'s ~878 KB binary and hybrid `epoll_wait(None)` zero-idle CPU profile, whereas `rio` (`wgpu`) maintains a larger GPU swapchain context (~80–150+ MB RSS).
- **Native Integration**: `smux` auto-detects `foot.ini` (`initial-color-theme=light`), preserves native ANSI palette indices, uses `foot`'s `OSC 52` → `wl_data_device` clipboard, and exposes `terminal_pid` + `OSC 2` titles for deterministic `srun`/Niri window targeting. (Kitty Graphics `APC G` payloads are dropped in `smux`, so GPU media features aren't passed through.)
- **When `rio` has an edge**: Full-screen HiDPI/4K thrash where 100% of cells change every frame (though `smux`'s 125 Hz `BatchDebounced` governor already absorbs most floods before host emission).

---

## Documentation Index

1. **[Codebase Analysis: tmux, GNU Screen, dvtm, and Zellij](file:///home/zerosign/Repositories/devtool/console/docs/01_codebase_analysis.md)**
   - Deep dive into grid structures, cell packing, line pointers, layout trees, and render loops across existing multiplexers.
   - Identifies structural bottlenecks: tmux's 5-byte packing & `memmove` trimming, Zellij's multi-threaded actor bus & `Vec<Vec>` allocations, dvtm's curses dependency.

2. **[Sources of Jank and Latency in Terminal Multiplexers](file:///home/zerosign/Repositories/devtool/console/docs/02_sources_of_jank_and_multiplexer_problems.md)**
   - Root-cause analysis of visual stutter, input latency, and tearing.
   - The double-IPC daemon penalty, uncoalesced TTY writes, escape sequence bloat, and PTY saturation.
   - Exhaustive list of engineering problems in terminal multiplexers.

3. **[Optimal Data Structures for an Ultra-Fast Multiplexer (Rust Implementation)](file:///home/zerosign/Repositories/devtool/console/docs/03_optimal_data_structures.md)**
   - 16-byte cache-aligned `TerminalCell` in Rust (`#[repr(C, align(16))]`, 4 cells per 64-byte L1 cache line).
   - Double-mapped virtual circular ring buffer via `memfd_create` and double `mmap` in Rust ($O(1)$ zero-branch wrapping history).
   - Zero-allocation 64-bit bitmask damage tracking (`PaneDamage`).
   - Contiguous flat-array Binary Space Partitioning (BSP) tree (`[Option<BspNode>; MAX_NODES]`) for splits.
   - Differential double-buffering with AVX2 SIMD line comparison in Rust.
   - Detailed Mermaid diagrams for memory layout, bitfields, array structures, and SIMD diffing.

4. **[Modern Linux Syscalls and OS Architecture](file:///home/zerosign/Repositories/devtool/console/docs/04_linux_modern_syscalls_and_architecture.md)**
   - Unified event loop: `epoll` + `signalfd` (synchronous `SIGWINCH`) + `pidfd_open` (race-free child exit monitoring).
   - High-throughput non-blocking PTY allocation (`posix_openpt`).
   - DEC Mode 2026 (Synchronized Output) for atomic Wayland surface commits.
   - Event loop batching (drain phase vs. 120 Hz debounced render phase) and vectorized `writev`.

5. **[Architecture Blueprint: High-Performance Linux Multiplexer](file:///home/zerosign/Repositories/devtool/console/docs/05_architecture_blueprint.md)**
   - Complete single-process system design and component diagram.
   - Concrete C data definitions for panes, splits, tabs, and screen buffers.
   - Step-by-step main event loop and render pipeline.
   - Head-to-head performance matrix vs. tmux and Zellij.

6. **[Reference Terminal Edge Cases & Foot Optimization Guide](file:///home/zerosign/Repositories/devtool/console/docs/06_terminal_integration_and_foot_optimization.md)**
   - In-depth investigation of `foot`, `alacritty`, and `rio`.
   - Why `foot` is the ideal target (Wayland-native, no built-in splits/tabs).
   - Handling edge cases: Mode 2026 sync, wide character boundary clipping (`CELL_SPACER`), mouse coordinate translation (SGR 1006), cursor virtualization (DECSCUSR), focus reporting (Mode 1004), and built-in box-drawing acceleration.

7. **[Side-by-Side Data Structure and Buffer Comparison Matrix](file:///home/zerosign/Repositories/devtool/console/docs/07_data_structure_comparison_matrix.md)**
   - Comprehensive comparative matrix covering cell memory, row storage, history buffers, scrolling complexity, damage granularity, and layout trees across all 7 analyzed projects.

8. **[Multiplexer Internal Lifecycle: Data Structures, Damage, and Rendering](file:///home/zerosign/Repositories/devtool/console/docs/08_multiplexer_lifecycle_damage_and_rendering.md)**
   - Tracing the complete 7-stage lifecycle of data and damage: Ingestion -> VTE Parsing -> Grid Mutation -> Damage Bitmasking -> BSP Composition -> SIMD Diffing -> Atomic Output.

9. **[Real-World Technical Workloads and Terminal Graphics Protocols](file:///home/zerosign/Repositories/devtool/console/docs/09_workload_analysis_and_graphics.md)**
   - Workload analysis for Neovim (floating popups, scroll regions, TrueColor SGR runs, focus events), `btop`/`nvtop` (10 Hz Braille graphs, RGB gradients, split contention isolation), and high-throughput CLI streaming.
   - Mechanics of Sixel, Kitty Graphics Protocol, and Rio/iTerm2 inline images in split panes: clipping, coordinate translation, and zero-copy shared memory (`/dev/shm`).

10. **[Comprehensive Pros and Cons of Each Implementation](file:///home/zerosign/Repositories/devtool/console/docs/10_pros_and_cons_of_each_implementation.md)**
    - Detailed strengths, weaknesses, memory trade-offs, and failure modes across tmux, GNU Screen, dvtm, Zellij, foot, alacritty, rio, and our proposed Linux single-process architecture.
    - Comparative evaluation matrix across latency, memory efficiency, scrollback performance, and rendering determinism.

11. **[Rendering I/O Mechanisms: mmap vs. io_uring vs. writev](file:///home/zerosign/Repositories/devtool/console/docs/11_rendering_io_mechanisms_mmap_iouring_writev.md)**
    - Why `mmap` directly on TTY/PTY output fails with `-ENODEV` (TTY line discipline architecture in `n_tty.c`).
    - Why `io_uring` is an anti-pattern for local multiplexers (queue depth 1 overhead, SQPOLL core spinning) vs. sub-microsecond vectorized `writev`.
    - Where `mmap` excels: double-mapped virtual history buffers and zero-copy `/dev/shm` Kitty image protocols.

12. **[Window and Split Resize Handling in Terminal Multiplexers](file:///home/zerosign/Repositories/devtool/console/docs/12_resize_handling_splits_and_windows.md)**
    - Complete 5-step resize lifecycle: `SIGWINCH` via `signalfd` $\rightarrow$ BSP integer geometry recomputation $\rightarrow$ Buffer adjustment $\rightarrow$ PTY notification (`TIOCSWINSZ`) $\rightarrow$ Atomic commit.
    - The Alternate Screen Rule: why Neovim/btop must NEVER be reflowed (strict truncation + cursor clamp) vs normal buffer wrapped line joins/splits.
    - Internal split border dragging and debouncing resize floods at 120 Hz.

13. **[SIMD Abstractions and Rust Crates for Differential Double-Buffering](file:///home/zerosign/Repositories/devtool/console/docs/13_simd_abstractions_and_rust_crates.md)**
    - Evaluation of Rust SIMD crates: `std::simd` (Portable SIMD), `wide`, `pulp`, `multiversion`, and pure LLVM autovectorization via `u128` chunks.
    - Benchmark, assembly output, and compilation trade-offs for 16-byte `TerminalCell` differential screen scanning.

14. **[Problem Sets, Success Metrics, and Benchmark Design](file:///home/zerosign/Repositories/devtool/console/docs/14_problem_success_metrics_and_benchmarks.md)**
    - Formulates hypotheses and concrete success metrics for PTY I/O delivery, virtual ring buffers, and SIMD diffing.
    - Architecture of the reproducible test suite in [playground/bench-all](file:///home/zerosign/Repositories/devtool/console/playground/bench-all).

15. **[Empirical Benchmark Results: I/O Delivery, Scrollback, and SIMD Diffing](file:///home/zerosign/Repositories/devtool/console/docs/15_empirical_benchmark_results.md)**
    - Real benchmark data measured on Linux kernel 7.2.10 (x86_64, Rust Nightly).
    - Proves `writev` (0.62 µs) is 450x faster than `io_uring` on PTYs, `memfd` virtual ring (64.5M lines/s) is 15x faster than tmux, and `std::simd` diffs a full 160x50 screen in 3.43 µs.

16. **[Neovim TUI Codebase Verification & Multiplexer Compatibility](file:///home/zerosign/Repositories/devtool/console/docs/16_neovim_tui_codebase_verification.md)**
    - Direct verification against Neovim's source code in `neovim/src/nvim/tui/`.
    - Confirms Neovim's 8-byte `UCell` structure, native DEC Mode 2026 synchronization queries (`DECRQM`), Mode 1004 focus reporting, DECSCUSR cursor shapes, DECSLRM vertical scroll margins, and `SIGWINCH` alternate screen re-rendering behavior.

17. **[Workload & Graphics Protocol Benchmark Design](file:///home/zerosign/Repositories/devtool/console/docs/17_workload_and_graphics_benchmark_design.md)**
    - Design of benchmark tests for Neovim TrueColor stream parsing, split contention isolation under a 10 Hz `btop` blast, and terminal graphics protocol clipping (Sixel vs Kitty Base64 vs Kitty `/dev/shm`).

18. **[Rendering Split Borders, Tabs, and Selector Popups](file:///home/zerosign/Repositories/devtool/console/docs/18_rendering_borders_tabs_and_popups.md)**
    - Comprehensive guide on rendering split border lines using the 4-bit directional bitmask algorithm (`BOX_CHARS`), handling window and pane intersections in $O(1)$.
    - Viewport composition with top or bottom tab bars, offset coordinate translations, and mouse mapping.
    - Modal selector popups (tmux-style pane selectors, session pickers, command palettes) with shadow borders and damage invalidation.

19. **[Designing an Ultra-Efficient Linux Terminal Multiplexer in Rust](file:///home/zerosign/Repositories/devtool/console/docs/19_efficient_multiplexer_design.md)**
    - Architectural specification grounded in the **"Efficiency First, Then Fast"** philosophy.
    - Covers the 5 pillars: Demand-paged lazy memory (`memfd`), true 0% CPU quiescence (`epoll(-1)`), algorithmic cache alignment (16B cell & 64-bit mask), vectorized atomic delivery (`writev`), and safe zero-panic Rust lifecycle management.
    - Detailed resource utilization profiles across idle, active editing, compiler streaming, and multi-pane setups.

20. **[Rio Glyph Protocol & Multiplexer Integration Specification](file:///home/zerosign/Repositories/devtool/console/docs/20_glyph_protocol_and_multiplexer_integration.md)**
    - Deep-dive into Raphael Amorim's Glyph Protocol in `rio/specs/glyph-protocol.md` and `rio/rio-vt/src/ansi/glyph_protocol.rs`.
    - Analysis of client implementations in `glyph-protocol-examples/` (`ratatui`, `bubbletea`, `ink`).
    - Multiplexer integration architecture: per-pane PUA session virtualization, avoiding cross-split collisions, wide (`width=2`) border guarding, and host capability negotiation.
    - Comprehensive guide to monitoring CPU and memory usage using `~/.config/fish/functions/systemd-usage.fish` via cgroups v2.

21. **[Page Faults, Memory Paging, and Frame-Pointer Profiling via `nix` and `perf`](file:///home/zerosign/Repositories/devtool/console/docs/21_page_faults_and_perf_profiling.md)**
    - Transitioning from raw `libc` to the safe, idiomatic `nix` crate (`nix = { path = "../../nix", features = [...] }`).
    - Paging dynamics of virtual ring buffers: demand-paging during warmup ($2,344$ minor page faults for 9.6 MB) vs **strictly ZERO page faults** in steady-state eviction.
    - Empirical profiling workflows using `nix::sys::resource::getrusage` and `perf record -e page-faults --call-graph fp` with `-C force-frame-pointers=yes`.

22. **[Scrollback Buffer Limits, Memory Bounding, and Dynamic Reclamation](file:///home/zerosign/Repositories/devtool/console/docs/22_scrollback_buffer_limits_and_memory_bounding.md)**
    - Why hard capacity bounding is critical to prevent runaway build outputs (`cargo build`, `find /`) from triggering the Linux OOM killer.
    - Comparison with other multiplexers (tmux 10% trim `memmove`, Zellij 10k `VecDeque` churn, Foot power-of-2 ring).
    - Mathematical and memory model of bounded virtual rings ($O(1)$ MMU wrapping, zero reallocation, strictly bounded virtual memory).
    - Dynamic capacity resizing and active physical RAM reclamation via `nix::sys::mman::madvise(MADV_DONTNEED)` for idle/background panes under memory pressure.

23. **[End-to-End Lifecycle and Trait Architecture in Rust](file:///home/zerosign/Repositories/devtool/console/docs/23_lifecycle_traits_and_end_to_end_flow.md)**
    - Complete zero-cost trait system decomposing the multiplexer into 7 decoupled stages: `EventReactor`, `ScrollbackStorage`, `VirtualTerminal`, `LayoutEngine`, `Compositor`, `DifferentialScanner`, and `OutputSink`.
    - `MultiplexerCore` top-level orchestrator driving the ingestion, debouncing, and rendering loop.
    - Compile-tested in `playground/bench-all/src/lifecycle.rs`.

24. **[Data-First Architecture and Concrete Memory Models](file:///home/zerosign/Repositories/devtool/console/docs/24_data_first_architecture_and_memory_models.md)**
    - Reversing the Java-style trait explosion: pinning down concrete data structures, cache alignment, and ownership models before traits.
    - Layout of `TerminalCell` (16 bytes, cache-aligned), `VirtualRingGrid`, `BspTree`, and `ScreenDoubleBuffer`.
    - Safe, lock-free borrow checker architecture with single-owner dispatch.

25. **[Calloop, Session, Buffer, and Viewport Architecture](file:///home/zerosign/Repositories/devtool/console/docs/25_calloop_session_buffer_viewport_architecture.md)**
    - Grounding the multiplexer into 4 concrete pillars: `Session` (the State), `Buffer` (the Data), `Viewport` (the Lens), and `calloop` (the Engine).
    - Eliminating trait objects for differential scanning: why `diff_and_render_rows` is strictly a pure function with SIMD inlining.
    - Single-threaded callback execution via `calloop::EventLoop<Session>` without `Arc<Mutex<...>>` or channel churn.

26. **[Output Pipeline Decomposition and Frame Lifecycle](file:///home/zerosign/Repositories/devtool/console/docs/26_output_sink_decomposition_and_frame_lifecycle.md)**
    - Decomposing the monolithic `OutputSink` into 5 distinct structs: `PhysicalCursor`, `Pen`, `FrameBuffer`, `FrameScope`, and `HostStdout`.
    - Complete frame lifecycle: atomic Mode 2026 synchronous updates, cursor hiding, incremental TrueColor/SGR deduplication via `Pen`, and final cursor synchronization.
    - Vectorized OS delivery via `writev` with non-blocking backpressure handling.

27. **[High-Level Architecture Simplification and DamageTracker](file:///home/zerosign/Repositories/devtool/console/docs/27_high_level_architecture_simplification_and_damage_tracker.md)**
    - Full elimination of trait soup: complete catalog of 14 concrete structs and 3 pure functions.
    - Hardware-accelerated 256-bit `DamageTracker` (`[u64; 4]`) with single-cycle `ctz` iteration.
    - Dual-tier damage flow (Pane $\rightarrow$ Compositor $\rightarrow$ Output) and fully validated test harness in `playground/bench-all/src/calloop_mux.rs`.

28. **[Cursor Blinking, Shapes (DECSCUSR), Mode 12, and Focus Edge Cases](file:///home/zerosign/Repositories/devtool/console/docs/28_cursor_blinking_shapes_and_focus_edge_cases.md)**
    - Resolving the 6 critical edge cases of blinking cursors in terminal multiplexers.
    - The Mode 2026 blink-timer reset bug (why toggling `?25l` on every frame freezes the cursor as solid ON).
    - Inactive pane cursor isolation and preserving **0.00% CPU quiescence** (why inactive cursors must be steady hollow boxes `▯` without software timers).
    - `DECSCUSR` ($P_s \in 1..6$) vs DEC Private Mode 12 interaction and RAII terminal exit restoration (`\x1b[0 q\x1b[?12l\x1b[?25h`).

29. **[Handling the 7 Core Multiplexer Edge Cases](file:///home/zerosign/Repositories/devtool/console/docs/29_handling_multiplexer_edge_cases.md)**
    - Concrete zero-trait handlers for CPR position queries (`\x1b[6n`), border-edge wide character/emoji clipping, SGR 1006 mouse translation, Mode 1004 focus synthesis, alternate screen scrollback routing, window title virtualization (OSC 0/2), and Mode 2026 batching.
    - Full sequence specifications and Rust code patterns.

30. **[Pane Borders, Padding, Margins, and Gaps](file:///home/zerosign/Repositories/devtool/console/docs/30_pane_borders_padding_margins_and_gaps.md)**
    - First-class geometric insets (`Insets`) for inner breathing space padding, outer margins, and i3/hyprland-style terminal gaps.
    - Exact PTY size derivation: $W_{\text{content}} = W_{\text{outer}} - \text{margin} - \text{border} - \text{padding}$ with `TIOCSWINSZ` propagation.
    - Directional box-drawing glyph rendering (`Rounded`, `Single`, `Double`, `Heavy`, `Ascii`, `None`) and interactive border hit-testing for mouse resizing.

31. **[Master Synthesis: Problems, Empirical Findings, and Architectural Principles](file:///home/zerosign/Repositories/devtool/console/docs/31_master_problem_statement_and_empirical_findings.md)**
    - The definitive catalog of terminal multiplexer bottlenecks, Linux OS kernel traps, and empirical benchmark measurements.
    - Complete master benchmark comparison matrix (Problem Sets 1 through 9).
    - Synthesis of the Zero-Trait architecture: 4 pillars (`Session`, `Buffer`, `Viewport`, `calloop`), 14 concrete structs, 3 pure functions, and the 5 Pillars of Efficiency.

32. **[TUI Inner Workings: Ratatui, Cursive, and Terminal Quirks](file:///home/zerosign/Repositories/devtool/console/docs/32_tui_inner_workings_ratatui_and_cursive_quirks.md)**
    - Deep dive into `ratatui/` and `cursive/` codebases.
    - Critical terminal quirks: wide glyph overwrite ghosting (`covered` cells), VS16 (`\u{FE0F}`) cursor advance unpredictability, horizontal shrink screen clearing, tmux scrollback garbage bugs on `\x1b[2J`, width $> 2$ Indic/grapheme drift, and the Jump Cost Threshold (reprinting vs CUP jumps).

33. **[Mouse Support: Tabs, Split Dragging, and Keybindings](file:///home/zerosign/Repositories/devtool/console/docs/33_mouse_support_tabs_split_dragging_and_keybindings.md)**
    - Comprehensive mouse architecture: zero-allocation SGR 1006 parser (`\x1b[<{btn};{col};{row}{M/m}`).
    - 3-zone spatial routing: Zone A (tab bar hit-testing & click-to-switch), Zone B (split border hit-testing & real-time drag resizing), Zone C (pane-relative coordinate virtualization $(x - px, y - py)$).
    - Unified table of mouse operations and synchronized keyboard bindings (`Alt+1..9`, `Ctrl+B h/j/k/l`, `Ctrl+B Ctrl+Arrows`).

34. **[UI Component Decomposition: TabBar and Border Hit-Testing](file:///home/zerosign/Repositories/devtool/console/docs/34_ui_component_decomposition_tabbar_and_borders.md)**
    - Decoupling UI presentation logic from the root `Session` god-object.
    - Independent `TabBar` component with `TabBarPosition` (`Top` / `Bottom`) and pure hit-testing returning typed intents (`TabBarAction::SelectTab`, `CloseTab`, `NewTab`).
    - Clean 6-line event delegation in `Session` avoiding borrow-checker contention.

35. **[Efficient Keybinding Engine and State Machine](file:///home/zerosign/Repositories/devtool/console/docs/35_efficient_keybinding_engine_and_state_machine.md)**
    - Designing a sub-nanosecond, zero-allocation keybinding engine matching tmux defaults (`Ctrl+B` prefix, `%` vertical split, `"` horizontal split, `c` new tab, `x` kill pane, `z` zoom, `n`/`p` tab cycle, `0..9` direct tab jump, `h/j/k/l` navigation).
    - Sub-nanosecond normal typing fast path (single byte comparison bypassing hash tables).
    - $O(1)$ flat array prefix table (`[Option<Action>; 128]`) and literal double-prefix forwarding (`Ctrl+B Ctrl+B` sends literal `Ctrl+B`).

36. **[Ownership Structure, Lifecycle Walkthrough, and BSP Pruning](file:///home/zerosign/Repositories/devtool/console/docs/36_ownership_model_lifecycle_walkthrough_and_bsp_pruning.md)**
    - Complete, step-by-step walkthrough of the multiplexer's ownership model from first principles.
    - The Separation Rule: `Tab` flat storage (`HashMap<u32, Pane>`) owning OS PTY handles and memory buffers vs `BspTree` index arena owning zero panes.
    - Tracing step-by-step transformations: 1 Foot window $\rightarrow$ adding a tab $\rightarrow$ 3 horizontal splits $\rightarrow$ 2 vertical splits $\rightarrow$ closing panes with sibling expansion and arena garbage compaction.

37. **[State Machine Evaluation (`state-machines-rs`) and Pure Index-Based BSP Trees](file:///home/zerosign/Repositories/devtool/console/docs/37_state_machine_evaluation_and_index_based_bsp.md)**
    - In-depth API evaluation of `state-machines-rs` vs zero-cost native Rust state machines. Why external DSLs add proc-macro baggage, typestate borrow friction, and 11x keystroke latency penalty.
    - Architectural redesign of the `Tab` $\leftrightarrow$ `BspTree` relationship into a pure index-based reference model (`NodeId = usize`).
    - Eliminating parent-child struct nesting and pointer tangles via contiguous arena storage with $O(1)$ free-list slot recycling and zero-reallocation sibling expansion.

38. **[OSC 7501 (Program Status Protocol) & Multiplexer Integration](file:///home/zerosign/Repositories/devtool/console/docs/38_osc_7501_program_status_protocol_and_multiplexer_integration.md)**
    - In-depth evaluation of Mitchell Hashimoto's Program Status Protocol (OSC 7501) from Superlogical / Rex.
    - Solving the fundamental "Tab & Split Blindness" problem without brittle activity or silence heuristics.
    - Data-first Rust integration: `PaneRecordStore` with LRU eviction, TabBar urgency badging (`⏳`, `✓`, `⚠️`, `✗`), split border headers, and Wayland desktop alert synthesis while preserving 0.00% CPU quiescence.

39. **[Wayland Clipboard (OSC 52), Tmux Copy-Mode, and Single-Binary `smux` Architecture](file:///home/zerosign/Repositories/devtool/console/docs/39_wayland_clipboard_osc52_and_copy_mode.md)**
    - Native Wayland clipboard integration via OSC 52 (`\x1b]52;c;<base64>\x1b\\`) and `wl-clipboard` fallback without X11 baggage.
    - Complete tmux copy-mode specification: `Ctrl+B [` to enter, arrow/hjkl navigation, PageUp/PageDown, `v`/`Space` selection, `y`/`Enter` copy, and linear text extraction from double-mapped virtual ring buffers.
    - Unification into a single, high-performance binary CLI `smux` (no multi-crate workspace split overhead).

40. **[Control Plane IPC, Unix Domain Socket API, and CLI Dispatch](file:///home/zerosign/Repositories/devtool/console/docs/40_control_plane_ipc_and_unix_socket_api.md)**
    - High-speed, lightweight Control Plane API over Unix Domain Socket (`$XDG_RUNTIME_DIR/smux/smux-$PID.sock`).
    - Elimination of gRPC/protobuf bloat in favor of sub-15µs line-delimited text/JSON requests.
    - Dual-mode `smux` binary (multiplexer host + CLI client: `smux new-tab`, `smux split`, `smux list-tabs`).
    - Single-threaded lock-free integration with `calloop::EventLoop<Session>`.
    - Scripting & integration workflows for Waybar desktop panels, Neovim Lua, and `fzf` pickers.

41. **[Head-to-Head Comparison: `smux` vs. tmux vs. Zellij vs. libghostty-vte vs. GNU Screen vs. Rio Mux](file:///home/zerosign/Repositories/devtool/console/docs/41_head_to_head_comparison_smux_vs_tmux_zellij_ghostty_screen_rio.md)**
    - Comprehensive 15-dimension comparative evaluation matrix across process models, memory architectures, keystroke latency, rendering pipelines, and modern protocols.
    - Deep-dive analyses against each competitor: why `smux`'s 0.3ns direct typing and double-mapped virtual ring outperform tmux's double IPC hop and Zellij's multi-threaded actor bus churn.
    - Complementary synergy with Ghostty (adopting Mitchell Hashimoto's OSC 7501) and Rio (Glyph protocol) while maintaining Linux CLI simplicity.

42. **[Interactive Ncurses TUI, DEC Special Graphics, and PTY Input Atomicity](file:///home/zerosign/Repositories/devtool/console/docs/42_interactive_ncurses_and_dec_graphics_support.md)**
    - Resolution of the `lqqqqqqk` border corruption: VT100 DEC Special Character & Line Drawing sets (`\x1b(0`, `\x1b(B`, SI `\x0f`, SO `\x0e`) and translation into Unicode box characters.
    - Deep diagnosis of ncurses `getch()` / `timeout(0)` escape sequence timeout trap in `nvtop`: why byte-by-byte PTY forwarding broke arrow/F-keys and how atomic stdin slice forwarding resolves it.
    - Device Status Report (`DSR 5` -> `\x1b[0n`) and OSC 10/11 background color response eliminating Neovim 0.12+ startup hangs.
    - Architectural comparison of how `tmux` (`tty-acs.c`) and `zellij` (`vte` parser & `PtyWriter`) handle terminal character sets and I/O atomicity.

43. **[Terminal Emulation Quirks, Kitty Keyboard Intermediates, and Multiplexer Compatibility](file:///home/zerosign/Repositories/devtool/console/docs/43_terminal_compatibility_fish_kitty_protocols_and_reverse_video.md)**
    - Diagnostic postmortem of prompt rewriting on Enter in `fish` shell caused by Kitty progressive keyboard protocol intermediate collision (`\x1b[=5u` vs ANSI.SYS `CSI u`).
    - Standardizing child pane environment identity to `TERM=xterm-256color` matching `tmux` and `zellij` best practices.
    - Implementation of SGR 7 (Reverse Video) and SGR 27 in the VTE and SIMD pen pipelines for interactive TUI selection highlighting (`nvtop`, `htop`, `fzf`).
    - Minimalist, distraction-free tmux-style pane borders with vibrant active green (`#50FA7B`) and muted inactive gray (`#555555`) styling.

44. **[Vtebench Stress Analysis, Unicode Wide-Characters, and Tmux Feature Parity](file:///home/zerosign/Repositories/devtool/console/docs/44_vtebench_unicode_wide_chars_and_tmux_parity.md)**
    - Comprehensive architectural postmortem of `vtebench` stress test artifacts: missing `\e[?1049l` / `\e[r` teardown trapping shells in restricted `DECSTBM` margins.
    - Double-width Unicode character alignment (CJK, Hangul, Emojis): dual-cell grid layout (`width = 2` primary cell + `width = 0, flags = 1` continuation spacer) preventing cursor phase drift.
    - Interactive tab renaming (`Ctrl+b ,`) with prompt rendering and editing.
    - Keyboard copy-mode (`Ctrl+b [`) with vim navigation, visual block selection, yanking to Wayland clipboard (OSC 52), and in-buffer regex/substring search (`/` and `?`) with `n`/`N` match jumping.
    - Pane zoom toggling (`Ctrl+b z`), paste buffer (`Ctrl+b ]`), directional focus (`Ctrl+b hjkl`), and rare VTE sequences (`CBT` `\x1b[Z`, `XTWINOPS` `\x1b[14t`/`\x1b[18t`).

45. **[VTEBench Postmortem: VT100 RIS (`\x1bc`), DECSTBM Margins, and Wide-Character Desync](file:///home/zerosign/Repositories/devtool/console/docs/45_vtebench_ris_margins_and_unicode_desync_fix.md)**
    - Resolution of persistent visual artifacts (stuck emojis, Hangul glyphs, duplicated shell prompts): full implementation of VT100 RIS (`ESC c` / `\x1bc`) and DECSTR (`CSI ! p` / `\x1b[!p`).
    - Conformance with VT100 `DECSTBM` cursor placement to home `(0, 0)` and robust handling of omitted/0-valued margin parameters matching `tmux`'s `screen_write_scrollregion`.
    - ECMA-48 Index (`IND` `\x1bD`) and Next Line (`NEL` `\x1bE`) support.
    - Elimination of wide-character continuation spacer corruption when overwriting wide glyphs with single-width characters, preventing column coordinate desynchronization with `foot`.
    - Empirical validation against `vtebench`: full test suite runs cleanly with zero leftover artifacts, prompt integrity restored, and scrolling benchmark execution times improved from 3000ms+ down to ~300ms.

46. **[Eliminating Gradient Flicker: Hardware Cursor Suppression (CIVIS/CNORM), PTY Burst Coalescing, and Comprehensive Perf Analysis](file:///home/zerosign/Repositories/devtool/console/docs/46_gradient_flicker_cursor_civis_and_perf_profile.md)**
    - Hardware cursor suppression during differential screen redraws: emitting `CIVIS` (`\x1b[?25l`) at `FrameScope::begin()` and restoring `CNORM` (`\x1b[?25h`) at `finish()`, preventing the cursor from rapidly dancing across gradient cells.
    - PTY burst draining and frame coalescing: non-blocking Calloop drain before rendering prevents slicing multi-chunk output bursts across multiple render cycles (eliminating horizontal tearing).
    - Zero-allocation integer-to-ASCII serialization for cursor positioning (`write_cursor_move`).
    - Detailed breakdown of `perf record` sampling symbols and `perf stat` hardware counters (2.01 IPC, 639 page faults, <3.5% `memcpy`).

47. **[Multi-Pane Border Margin Containment: Resolving PTY Size Mismatch and Cursor Overflow](file:///home/zerosign/Repositories/devtool/console/docs/47_multipane_content_margins_and_cursor_bounds.md)**
    - Diagnosing the prompt overflow and bottom border collision: child shells receiving outer viewport dimensions rather than inset box content dimensions (`width - 2`, `height - 2`).
    - Adding synchronized `content_size()` and `content_origin()` helpers with automatic `TIOCSWINSZ` propagation across split, resize, zoom, and close events.
    - Clamping physical cursor coordinates within inner box boundaries, preventing prompts and cursor from ever reaching the bottom border line (`y + height - 1`) or spilling onto the tab bar.
    - Automated unit test verification with 23 passing tests.

48. **[SGR Empty Parameter Reset and Background Color Erase (BCE)](file:///home/zerosign/Repositories/devtool/console/docs/48_sgr_empty_param_reset_and_bce_fix.md)**
    - Eliminating Neovim floating window and file explorer highlight residue (white/light-gray background rectangles).
    - Conformance with ECMA-48 § 5.4.2: mapping empty/omitted SGR sequences (`\x1b[m`) to SGR 0 (`Pen::DEFAULT`), fixing 41,914 ignored reset sequences in Neovim.
    - Full Background Color Erase (BCE) implementation across `ED` (`CSI J`), `EL` (`CSI K`), `ECH` (`CSI X`), `DCH` (`CSI P`), `ICH` (`CSI @`), and scroll region exposure.
    - Verified with unit tests (24 passed) and installed host release (719 KB) and static musl binary (825 KB).

49. **[Workload Record & Replay Benchmarks: `smux` vs `tmux`](file:///home/zerosign/Repositories/devtool/console/docs/49_record_replay_benchmarks_smux_vs_tmux.md)**
    - Real-world developer workload benchmarking harness comparing `smux` and `tmux` under identical deterministic conditions.
    - Evaluates scripted Neovim sessions, 5.23 MB asciicast stream replay (`neovim-session.cast`), and multi-pane log streaming contention (`journalctl` / `rmpc`).
    - Measures runtime, throughput, peak RSS, and hardware counters via Linux `perf stat` (cycles, instructions, IPC, context switches, page faults, branch misses).
    - Empirical data: `smux` delivers 2.2x–2.5x higher throughput, 60–70% fewer CPU cycles, 17.9x fewer context switches, and saves over 2.17 billion instructions per run. Automatically logs to CSV and TXT.

50. **[TrueColor Standards Conformance (T.416) and Kitty Graphics Architecture](file:///home/zerosign/Repositories/devtool/console/docs/50_truecolor_conformance_and_kitty_graphics_architecture.md)**
    - Verifying compatibility with the [vtdn.dev](https://vtdn.dev) terminal reference standards.
    - Exporting `COLORTERM=truecolor` to child environments to unlock 24-bit direct color across CLI applications (`neovim`, `btop`, `bat`, `delta`).
    - Implementing ITU-T T.416 colon-separated sub-parameter syntax (`38:2::r:g:b`, `48:2::r:g:b`) alongside standard semicolon syntax (`38;2;r;g;b`).
    - Eliminating dim colors via Tagged Color Word architecture: preserving native ANSI escape codes (`\x1b[30..37m`, `\x1b[90..97m`) so the host terminal theme (`foot` Tokyo Night) applies natively without hardcoded Tango RGB degradation.
    - Architectural roadmap for fast Kitty graphics protocol (`APC G ... ST`) in terminal multiplexers: split boundary clipping, viewport coordinate rewriting, and zero-copy `/dev/shm` shared memory transfers.

51. **[Hardware Performance Counter Analysis: Branching, Cache Architecture, and Efficiency Optimization](file:///home/zerosign/Repositories/devtool/console/docs/51_hardware_profiling_branching_cache_and_efficiency_analysis.md)**
    - Empirical hardware PMU performance audit with `kernel.perf_event_paranoid=1` across cycles, instructions, IPC, cache misses, branch misses, page faults, and context switches.
    - Red Hat Developer methodology compliance: measured 3.44 cache misses per 1,000 instructions (passing threshold < 5.0).
    - Cache line alignment analysis: 16-byte aligned `TerminalCell` packing 4 cells per 64-byte L1 cache line with double-mapped virtual ring buffer (`memfd`).
    - Branch misprediction profiling: 0.97% branch miss rate with sampling of VTE state table jumps and UTF-8 validation hotspots.
    - Implemented efficiency optimizations: incremental damage blitting (-27.3% output data rendered), vectorized row skipping (`front_row == back_row` via SIMD `memcmp`), direct 7-bit ASCII fast-path, and 64 KB PTY read buffer.
    - Comprehensive architectural optimization roadmap (horizontal column damage bounds, run-length space coalescing with ECH/CUF, tab bar dirty latch, keystroke zero-latency fast-path).

52. **[Complete Migration from Nix/Libc to Rustix: Inlined Syscalls, Zero-TLS Error Handling, and Atomic PTY Allocation](file:///home/zerosign/Repositories/devtool/console/docs/52_rustix_migration_and_atomic_pty_allocation.md)**
    - Eradicating C library wrapper jumps and thread-local storage overhead (`*__errno_location()`) in hot I/O loops via `rustix` `linux_raw` inline assembly syscalls.
    - Atomic pseudo-terminal allocation via `openpt` + `unlockpt` + `ioctl_tiocgptpeer`, eliminating `/dev/pts/X` string formatting and TOCTOU namespace races.
    - Migrating anonymous virtual circular ring buffer allocation (`memfd_create`, `mmap`, `ftruncate`, `madvise`, `munmap`) and process signal handling to type-safe RAII `OwnedFd` handles.
    - Head-to-head benchmarking against `master`: +5.6% to +18.2% higher PTY ingestion throughput (up to 35.18 MB/s), 7.7% fewer CPU cycles, and 24 KB lean static footprint (886 KB stripped).

53. **[Adaptive Kinetic Motion Render Governor: Sub-Millisecond Typing Responsiveness and Bulk Flood Batching](file:///home/zerosign/Repositories/devtool/console/docs/53_adaptive_kinetic_motion_render_governor.md)**
    - Resolving the terminal multiplexer latency-vs-throughput paradox with a continuous Kinetic Energy reservoir ($E \in [0, 1000]$).
    - Human keystrokes deliver an instant kinetic impulse ($E = 1000$), enabling immediate fast-path flushes (< 200 µs) for Neovim typing, cursor navigation, and LSP autocomplete popups.
    - PTY read bytes exert kinetic drag ($\Delta E = n / 4$), smoothly decaying into 125 Hz (8 ms) debounced batching during compilation logs and `cat` streams to preserve 200+ MB/s bulk throughput.
    - Multi-tier safety guards: 1 ms spacing ceiling (capping key repeat at 1000 FPS), DEC 2004 bracketed and raw paste burst suppression, and background spinner isolation.
    - Empirical measurement across 500 samples: P50 typing latency plummeted from 8,179 µs (8.18 ms) down to 159.6 µs (0.16 ms) — a 51x reduction achieving exact parity with `tmux` (159.4 µs).

54. **[Stashed Panes Architecture and Unified Theming Engine: Dynamic Scratchpads and Foot Palette Integration](file:///home/zerosign/Repositories/devtool/console/docs/54_stashed_panes_and_unified_theming_engine.md)**
    - Non-static layout architecture: parking active panes (e.g. AI chat agents like `antigravity`, development servers, build runners) into a session-wide background stash pool (`Ctrl+B s` / `smux hide-pane`).
    - PTY non-blocking invariant: background processes continue running and ingesting into their virtual scrollback `Buffer` and `PaneGrid` without freezing on full kernel PTY buffers.
    - Interactive restoration via Choose-Tree (`Ctrl+B w` / `smux unhide-pane <ID>`): dedicated `── Stashed Panes [N] ──` section displaying process name, dimensions, and parked duration; restores as an automatic split or new tab.
    - Centralized, modular theme engine (`src/theme.rs`) replacing hardcoded RGBA values with presets (`light`, `tokyo-night`, `catppuccin`, `gruvbox`, `nord`, `ansi`).
    - Native Foot terminal integration: auto-detects `initial-color-theme=light` from `~/.config/foot/foot.ini`, respects `~/.config/smux/smux.toml`, and eliminates black-on-dark selection contrast bugs.

55. **[Comprehensive Mathematical, Layout, and Memory Calculations](file:///home/zerosign/Repositories/devtool/console/docs/55_comprehensive_mathematical_and_layout_calculations.md)**
    - An exhaustive technical taxonomy and mathematical reference of all calculations across smux: Memory alignment (64B L1 line & 4KB page bounds), BSP tree recursive geometric subdivision, directional Manhattan focus metrics, 2D VTE circular pointer arithmetic, 64-bit SWAR bit-twiddling, kinetic motion pacing physics, and centered UI layout formulas.

56. **[Comprehensive Algorithms and Data Structures Reference](file:///home/zerosign/Repositories/devtool/console/docs/56_comprehensive_algorithms_and_data_structures.md)**
    - An exhaustive technical guide to all fundamental data structures, memory layouts, invariants, and algorithms in smux: 16-byte cache-aligned `TerminalCell` packing, double-mapped virtual circular memory ring, flat-array `BspArena` tree pruning, hardware CTZ damage bit-skipping, differential SIMD double-buffer diffing with jump cost threshold, and dual-layer `pidfd` lifecycle management.

57. **[Comprehensive Protocols Reference](file:///home/zerosign/Repositories/devtool/console/smux/docs/57_comprehensive_protocols_reference.md)**
    - Authoritative specification of all protocols in `smux`: Control Plane Unix socket IPC (including `session`/`terminal_pid`/`tty` metadata and all 19 commands), VTE/ANSI/CSI/DECSET/DECRQM/XTSAVE/ITU-T T.416 escape handling, host terminal integration (OSC 2 window titles, OSC 52 clipboard, DEC 2004 bracketed paste, SGR 1006 mouse), and OSC 7501 structured program status reporting.

58. **[3-Way Benchmarks (`smux` vs `tmux` vs `zellij`) & Day-to-Day Metrics Guide](file:///home/zerosign/Repositories/devtool/console/smux/docs/58_3way_benchmarks_and_metrics_guide.md)**
    - Explains what each benchmark metric (`Bytes Rendered`, `task-clock`, `cycles`, `instructions`, `min/P50/P90/P99` typing latency, `Ctrl+C` reaction) means in everyday terminal and Neovim workflows, and records all observed 3-way and checkpoint benchmark numbers.

59. **[Emoji Presentation (VS16), Nerd Font PUA, and Width Alignment](file:///home/zerosign/Repositories/devtool/console/smux/docs/59_emoji_presentation_vs16_and_nerd_font_width_alignment.md)**
    - Root-cause analysis of orphaned characters and horizontal phase drift when running `opencode` and emoji-rich CLIs: `U+FE0F` silently dropped, grid width 1 vs host width 2.
    - Problem specification superseded in implementation details by doc 60 (VS16-always-wide rule, erase pair repair).

60. **[VS16 Emoji Promotion & Wide-Pair Invariant — Implementation Plan](file:///home/zerosign/Repositories/devtool/console/smux/docs/60_vs16_emoji_promotion_wide_pair_invariant_plan.md)**
    - Contract-first plan: the Wide-Pair Invariant as a `ScreenBuffer` API, unconditional VS16 promotion (matching `tmux` `variation-selector-always-wide` default and OpenTUI's 2-cell assumption), Mode-2027 anchor promotion, erase/shift pair repair, and a fake-host width-model symmetry test harness.

61. **[Lag & Throughput Regression Tracking — Inventory, Gaps, and Pipeline](file:///home/zerosign/Repositories/devtool/console/smux/docs/61_lag_throughput_regression_tracking_pipeline.md)**
    - Inventory of the existing harnesses (`run_benchmarks.py`, `bench_event_loop.py`, `bench_3way.py`, `vtebench`, docs 49/58) and the gaps (no machine-readable baselines, no commit attribution, no gate command, no microbenches, no CI policy).
    - Six-phase pipeline: shared `bench_common.py`, `baseline.json` budgets, bisect-able `regression_check.py`, pre-push hook cadence, `divan` in-process microbenches, split hosted/local CI — plus the concrete guardrails it provides to the doc-60 VS16 work.

62. **[Attention Pipeline (Bell, OSC 9/777/99) — E2E Flow Audit & Plan](file:///home/zerosign/Repositories/devtool/console/smux/docs/62_attention_pipeline_bell_osc9_osc99_plan.md)**
    - Code-verified audit: BEL swallowed, OSC 9 mis-scoped, OSC 99 unhandled, notifications from background panes queued forever (active-pane-only drain), and the docs-38 urgency machinery existing with no consumer.
    - Design: presentational vs attention drain split, `HostBridge.bell_latched` (latch, never a queue), pane-attributed OSC 777 re-emission, derived per-tab attention badge (the one real contract change: `TabItem { title, badge }`), documented Wayland drop policy for CSI `1t/5t` and OSC 1337.

63. **[Sixel Overlay Lifecycle — Stale Album Art Under Multiplexed Diffing](file:///home/zerosign/Repositories/devtool/console/smux/docs/63_sixel_overlay_lifecycle.md)**
    - Root cause: two diff layers (rmpc + smux) with the multiplexer blind to host-side pixels it forwarded; `clear_area`'s spaces hit cells the grid already believed blank.
    - Fix as contract: `SixelState` lifecycle (arm/force/disarm) owned per pane, `CellPx::cover_rect` geometry, `Compositor::force_reemit` for damaged rows crossing live overlays; E2E test proves later blank writes erase art.


64. **[OSC / Terminal Protocol Coverage Matrix & Gap Plans](file:///home/zerosign/Repositories/devtool/console/smux/docs/64_osc_protocol_coverage_matrix_and_gap_plans.md)**
    - Code-verified FULL/PARTIAL/REJECTED matrix for every nudge/state protocol (OSC 9/52/99/133/777/7501, Sixel/Kitty APC, BEL, tmux pass-through), with a **foot-first host policy**: we implement only what foot natively consumes or what surfaces in smux's own UI; host-facing protocols foot ignores (7501 relay, kitty graphics, 633/1337) are explicit rejections with evidence.
    - Two architecture filters gate the roadmap: **foot-first** (implement only what foot consumes or smux's own UI shows) and **smux-as-is** (no protocol-level client/server — no subscriptions/streams/attach; the one-shot control plane stays). Sequenced plans: 7501 auto-clear wiring (XS), OSC 52 SET relay (S), OSC 133 prompt-jump + exit-code surfacing (M); 7501 host relay and IPC push stream rejected as R6/R7 with sketches retained.
