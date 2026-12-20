# Rendering, SIMD Diff & Frame Scheduling

## 1. Frame Pipeline (`Session::render_frame`)

1. **Tab bar pass (`render_tab_bar`)**: `TabBar::draw_if_needed` redraws only when tabs, active index, attention badges, or chrome overlays (tab rename / search prompt) change.
2. **Pane composition (`compose_panes`)**: Blits only dirty rows (`DamageTracker`) for live panes (`scroll_offset == 0`) or scrollback rows, reconciles forwarded Sixel/Kitty `OverlayLayer`s (via `PixelSource` / `HostBridge::take_pixels` -> `Compositor::sync_pixels`) and forces re-emission of overlapping or cleared strips via `TerminalCell::SENTINEL` (dropping live pixel rects while scrolled back), applies selection highlights, draws thin split dividers (`│`/`─`), and paints `InteractionMode::Switcher` if active.
3. **Differential emission (`ui/simd.rs` + `ui/sink.rs`)**: `diff_and_render_rows_with_extras` compares `Compositor::front` vs `Compositor::back` using AVX2/SSE2 (`find_next_diff_col`) and emits minimal cursor moves, SGR attributes (`Pen`), hyperlinks, underline colors, and grapheme clusters into `Display::buf` inside a synchronized update (`?2026h`/`?2026l`).
4. **Event egress & flush**: `FrameEvents::flush` updates OSC 9 progress and OSC 22 pointer shape mirrors and forwards active-pane APC/clipboard events, `Attention::flush` emits watch-aware bells and attributed notifications, and `Display::flush` writes to stdout via `writev`.

## 2. Kinetic Frame Scheduler (`ui/scheduler.rs`)

`FrameScheduler` reconciles sub-millisecond typing latency with high-throughput bulk ingestion using an integer energy reservoir ($E \in [0, 1000]$):

- **Keystroke impulse**: Human keystroke outside paste sets $E = 1000$.
- **Byte drag**: Each PTY read subtracts $\lfloor \text{bytes} / 4 \rfloor$ from $E$.
- **Time decay**: $E$ decays over time ($\approx 25\text{ ms}$ half-life).
- **Decision (`evaluate`)**:
  - High energy ($E > 300$) and not in DEC `?2026` sync mode -> `FlushMode::Immediate`.
  - Bulk flood ($E \le 300$) -> `FlushMode::BatchDebounced` (coalesces up to 16 zero-timeout PTY drain ticks at ~125 Hz / 8 ms).
  - Active DEC `?2026` sync frame -> `FlushMode::Wait` until sync ends or timeout expires.
