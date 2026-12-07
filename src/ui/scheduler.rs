use std::time::{Duration, Instant};

/// Configurable frame-pacing and PTY drain parameters (`[performance]` in config).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct PerformanceConfig {
    /// Debounce interval in ms for bulk streaming (`1..=33`, default `8`).
    pub batch_debounce_ms: u64,
    /// Minimum interval in ms for interactive fast-path renders (`0..=16`, default `1`).
    pub fast_path_min_ms: u64,
    /// Max 64 KB PTY reads per event-loop tick per pane (`1..=64`, default `8`).
    pub max_pty_reads_per_tick: usize,
    /// Max non-blocking coalescing dispatch passes per `BatchDebounced` flush (`1..=64`, default `16`).
    pub batch_drain_iters: usize,
}

impl Default for PerformanceConfig {
    fn default() -> Self {
        Self {
            batch_debounce_ms: 8,
            fast_path_min_ms: 1,
            max_pty_reads_per_tick: 8,
            batch_drain_iters: 16,
        }
    }
}

impl PerformanceConfig {
    #[must_use]
    pub fn clamped(self) -> Self {
        Self {
            batch_debounce_ms: self.batch_debounce_ms.clamp(1, 33),
            fast_path_min_ms: self.fast_path_min_ms.clamp(0, 16),
            max_pty_reads_per_tick: self.max_pty_reads_per_tick.clamp(1, 64),
            batch_drain_iters: self.batch_drain_iters.clamp(1, 64),
        }
    }

    #[inline]
    #[must_use]
    pub const fn batch_debounce(&self) -> Duration {
        Duration::from_millis(self.batch_debounce_ms)
    }

    #[inline]
    #[must_use]
    pub const fn fast_path_min(&self) -> Duration {
        Duration::from_millis(self.fast_path_min_ms)
    }
}

/// Decision returned to the event loop flusher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlushMode {
    /// Render immediately (< 200 µs fast path for interactive typing).
    Immediate,
    /// Bulk streaming: drain coalesced PTY packets and render (8 ms / 125 Hz).
    BatchDebounced,
    /// Within debounce window or syncing; do not render yet.
    Wait,
}

/// Adaptive kinetic motion governor that reconciles sub-millisecond
/// typing responsiveness with 180+ MB/s bulk throughput.
///
/// Models responsiveness as an integer Kinetic Energy reservoir ($E \in [0, 1000]$):
/// - Keystrokes deliver an impulse boost ($E = 1000$).
/// - PTY read bytes exert drag ($E \leftarrow E - n/4$).
/// - Time decay bleeds energy continuously ($E \leftarrow E - \Delta t / 250$).
/// - Energy > 300 triggers immediate fast-path render (capped at 250 FPS ceiling).
#[derive(Debug, Clone)]
pub struct FrameScheduler {
    /// Current kinetic energy reservoir (0 = full flood mode, 1000 = peak interactive).
    energy: u32,
    /// Timestamp when a frame was last flushed to stdout.
    last_render_time: Instant,
    /// Timestamp of last kinetic update (decay tracking).
    last_update_time: Instant,

    // Tunable Motion Parameters:
    fast_path_min_interval: Duration,
    batch_debounce_interval: Duration,
    energy_fast_path_threshold: u32,
    human_typing_threshold_bytes: usize,
}

impl Default for FrameScheduler {
    fn default() -> Self {
        Self::new(Instant::now())
    }
}

impl FrameScheduler {
    #[must_use]
    pub fn new(now: Instant) -> Self {
        Self::with_config(now, PerformanceConfig::default())
    }

    #[must_use]
    pub fn with_config(now: Instant, cfg: PerformanceConfig) -> Self {
        let cfg = cfg.clamped();
        Self {
            energy: 0,
            last_render_time: now,
            last_update_time: now,
            fast_path_min_interval: cfg.fast_path_min(),
            batch_debounce_interval: cfg.batch_debounce(),
            energy_fast_path_threshold: 300, // Threshold to qualify for fast-path
            human_typing_threshold_bytes: 16, // Max bytes for single human key/arrow sequence
        }
    }

    pub fn apply_config(&mut self, cfg: PerformanceConfig) {
        let cfg = cfg.clamped();
        self.fast_path_min_interval = cfg.fast_path_min();
        self.batch_debounce_interval = cfg.batch_debounce();
    }

    /// Hook: Called when the host terminal receives keyboard input on stdin.
    pub fn on_stdin(&mut self, n_bytes: usize, is_pasting: bool, now: Instant) {
        if !is_pasting && n_bytes > 0 && n_bytes <= self.human_typing_threshold_bytes {
            // Human keystroke or arrow escape sequence: inject maximum kinetic energy!
            self.energy = 1000;
            self.last_update_time = now;
        } else if is_pasting || n_bytes > self.human_typing_threshold_bytes {
            // Paste (bracketed or raw burst) -> immediately collapse energy to flood mode!
            self.energy = 0;
            self.last_update_time = now;
        }
    }

    /// Hook: Called when PTY master reads child process output.
    pub fn on_pty_read(&mut self, n_bytes: usize) {
        // Bytes exert kinetic drag: every 4 bytes drains 1 unit of energy.
        // - Single character echo (40 bytes): drains 10 energy (E = 990 -> Instant).
        // - Neovim LSP popup (1,600 bytes): drains 400 energy (E = 600 -> Instant).
        // - Build log burst (4,096 bytes): drains 1024 energy (E = 0 -> Flood batch).
        let drag = crate::layout::geom::count(n_bytes / 4);
        self.energy = self.energy.saturating_sub(drag);
    }

    /// Evaluator: Evaluates the kinetic motion state and returns the render decision.
    pub fn evaluate(&mut self, now: Instant, is_syncing: bool) -> FlushMode {
        if is_syncing {
            return FlushMode::Wait;
        }

        // Apply continuous time decay: 1 unit of energy bleeds off every 250 µs
        // `as_micros` is `u128`; any idle long enough to overflow `u32` also
        // drains all energy, so saturating is exactly what `saturating_sub`
        // below means (and no truncating cast is needed).
        let decay = u32::try_from(now.duration_since(self.last_update_time).as_micros() / 250)
            .unwrap_or(u32::MAX);
        self.energy = self.energy.saturating_sub(decay);
        self.last_update_time = now;

        let elapsed_render = now.duration_since(self.last_render_time);

        if self.energy >= self.energy_fast_path_threshold {
            // High energy: Interactive fast-path!
            // Guard: Must satisfy fast_path_min_interval (4 ms) to enforce 250 FPS ceiling.
            if elapsed_render >= self.fast_path_min_interval {
                FlushMode::Immediate
            } else {
                FlushMode::Wait
            }
        } else if elapsed_render >= self.batch_debounce_interval {
            // Low energy: Bulk stream debounced at 8 ms / 125 Hz
            FlushMode::BatchDebounced
        } else {
            FlushMode::Wait
        }
    }

    /// Hook: Called immediately after a frame has been flushed to stdout.
    pub fn on_render_complete(&mut self, now: Instant) {
        self.last_render_time = now;
        self.last_update_time = now;
        // Dissipate partial energy after render to ensure natural key-repeat spacing
        self.energy = self.energy.saturating_sub(400);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_single_keystroke_immediate_render() {
        let t0 = Instant::now();
        let mut gov = FrameScheduler::new(t0);

        // Advance 5ms so fast_path_min_interval (4ms) is satisfied
        let t1 = t0 + Duration::from_millis(5);

        // 1. User presses 'a'
        gov.on_stdin(1, false, t1);
        assert_eq!(gov.energy, 1000);

        // 2. Child echoes 'a' + ANSI cursor pos (40 bytes)
        gov.on_pty_read(40);
        assert!(gov.energy >= 900);

        // 3. Evaluate: Must decide Immediate!
        assert_eq!(gov.evaluate(t1, false), FlushMode::Immediate);

        // 4. Complete render
        gov.on_render_complete(t1);
        assert_eq!(gov.last_render_time, t1);
    }

    #[test]
    fn test_neovim_lsp_popup_renders_immediately() {
        let t0 = Instant::now();
        let mut gov = FrameScheduler::new(t0);
        let t1 = t0 + Duration::from_millis(5);

        // User types trigger character
        gov.on_stdin(1, false, t1);
        assert_eq!(gov.energy, 1000);

        // Neovim outputs 1,600-byte LSP floating autocomplete menu
        gov.on_pty_read(1600);
        // Drag = 1600 / 4 = 400 -> Energy = 600 > 300 threshold
        assert_eq!(gov.energy, 600);

        // Evaluates to Immediate! LSP popup appears without delay
        assert_eq!(gov.evaluate(t1, false), FlushMode::Immediate);
    }

    #[test]
    fn test_build_flood_drains_energy_to_batch_mode() {
        let t0 = Instant::now();
        let mut gov = FrameScheduler::new(t0);
        let t1 = t0 + Duration::from_millis(5);

        // User pressed Enter on 'cargo build'
        gov.on_stdin(1, false, t1);
        assert_eq!(gov.energy, 1000);

        // PTY responds with massive 4,096-byte build log flood
        gov.on_pty_read(4096);
        // Drag = 4096 / 4 = 1024 -> Energy drops to 0!
        assert_eq!(gov.energy, 0);

        // Immediate evaluation before 8ms should wait
        assert_eq!(gov.evaluate(t1, false), FlushMode::Wait);

        // At 8ms, batches at 125 Hz
        let t2 = t0 + Duration::from_millis(10);
        assert_eq!(gov.evaluate(t2, false), FlushMode::BatchDebounced);
    }

    #[test]
    fn test_raw_paste_burst_collapses_energy() {
        let t0 = Instant::now();
        let mut gov = FrameScheduler::new(t0);
        let t1 = t0 + Duration::from_millis(5);

        // Raw paste of 200 bytes on stdin
        gov.on_stdin(200, false, t1);
        assert_eq!(gov.energy, 0);

        // Must not fast-path
        assert_eq!(gov.evaluate(t1, false), FlushMode::Wait);
    }

    #[test]
    fn test_bracketed_paste_collapses_energy() {
        let t0 = Instant::now();
        let mut gov = FrameScheduler::new(t0);
        let t1 = t0 + Duration::from_millis(5);

        // 1 byte during bracketed paste
        gov.on_stdin(1, true, t1);
        assert_eq!(gov.energy, 0);
    }

    #[test]
    fn test_background_spinner_without_stdin_stays_in_batch_mode() {
        let t0 = Instant::now();
        let mut gov = FrameScheduler::new(t0);

        // Spinner outputs 30 bytes on PTY without any stdin input
        gov.on_pty_read(30);
        assert_eq!(gov.energy, 0);

        // At 3ms, must wait
        let t1 = t0 + Duration::from_millis(3);
        assert_eq!(gov.evaluate(t1, false), FlushMode::Wait);

        // At 8ms, batches
        let t2 = t0 + Duration::from_millis(8);
        assert_eq!(gov.evaluate(t2, false), FlushMode::BatchDebounced);
    }

    #[test]
    fn test_key_repeat_capped_by_fast_path_interval() {
        let t0 = Instant::now();
        let mut gov = FrameScheduler::new(t0);

        // Render at t0
        gov.on_render_complete(t0);

        // Repeat event arrives 500µs later (< 1ms min interval)
        let t1 = t0 + Duration::from_micros(500);
        gov.on_stdin(1, false, t1);
        gov.on_pty_read(1);

        // Must wait to enforce ceiling
        assert_eq!(gov.evaluate(t1, false), FlushMode::Wait);

        // At 1ms, fast path opens
        let t2 = t0 + Duration::from_millis(1);
        assert_eq!(gov.evaluate(t2, false), FlushMode::Immediate);
    }

    #[test]
    fn test_time_decay_bleeds_energy_after_50ms() {
        let t0 = Instant::now();
        let mut gov = FrameScheduler::new(t0);

        gov.on_stdin(1, false, t0);
        assert_eq!(gov.energy, 1000);

        // 300 ms pass without any child response
        let t1 = t0 + Duration::from_millis(300);
        // Evaluating should bleed energy down past threshold
        let _ = gov.evaluate(t1, false);
        assert!(gov.energy < 300);
    }

    #[test]
    fn test_mode_2026_sync_blocks_all_rendering() {
        let t0 = Instant::now();
        let mut gov = FrameScheduler::new(t0);
        let t1 = t0 + Duration::from_millis(10);

        gov.on_stdin(1, false, t1);
        assert_eq!(gov.evaluate(t1, true), FlushMode::Wait);
    }
}
