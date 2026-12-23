use rustix::process::{Pid, Signal, WaitOptions, kill_process_group, waitpid};
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction};

use crate::input::bindings::KeyEngine;
use crate::input::paste::{PASTE_END, PASTE_START};
use crate::layout::bsp::{CellPx, GridSize, Rect, ResizeDirection, SplitAxis};
use crate::layout::geom::ScreenLayout;
use crate::mux::pane::Drain;
pub use crate::mux::workspace::{Pane, StashedPane, Tab, Workspace};
use crate::term::cell::TerminalCell;
use crate::ui::compositor::{Compositor, Viewport};
use crate::ui::scheduler::{FlushMode, FrameScheduler, PerformanceConfig};
use crate::ui::sink::Display;
use crate::ui::switcher::PaneSwitcher;
use crate::ui::tabbar::{TabBar, TabBarPosition};
use crate::ui::theme::Theme;

#[derive(Debug, Clone, Copy)]
pub struct SplitDragState {
    pub split_node_id: usize,
    pub axis: SplitAxis,
    pub bounds: Rect,
}

/// Exclusive session-wide UI interaction state (at most one active at a time).
#[derive(Default)]
pub enum InteractionMode {
    #[default]
    Normal,
    RenamingTab(String),
    Switcher(PaneSwitcher),
    /// Controls how the window title should be updated.
    DraggingSplit(SplitDragState),
}

/// Host environment metadata for this multiplexer instance.
#[derive(Debug, Clone)]
pub struct HostInfo {
    /// Process ID of this smux multiplexer instance.
    pub pid: u32,
    /// Process ID of the parent terminal emulator (e.g. foot, alacritty).
    pub terminal_pid: u32,
    /// Controlling TTY path of the host terminal (e.g. "/dev/pts/0"), if any.
    pub tty: Option<String>,
    /// Unix socket path for the control server (empty in headless tests).
    pub sock_path: String,
}

impl HostInfo {
    /// Detects host process, parent terminal, and controlling TTY metadata.
    #[must_use]
    pub fn detect(sock_path: String) -> Self {
        let pid = std::process::id();
        let terminal_pid =
            rustix::process::getppid().map_or(0, |p| u32::try_from(p.as_raw_pid()).unwrap_or(0));
        let tty = std::fs::read_link("/proc/self/fd/0")
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty());
        Self {
            pid,
            terminal_pid,
            tty,
            sock_path,
        }
    }

    /// Formats the host metadata as JSON fields for IPC responses.
    #[must_use]
    pub fn json_fields(&self) -> String {
        let tty = self.tty.as_deref().unwrap_or("unknown");
        format!(
            r#""pid":{},"terminal_pid":{},"tty":"{}""#,
            self.pid, self.terminal_pid, tty
        )
    }
}

impl InteractionMode {
    #[must_use]
    pub const fn is_switcher(&self) -> bool {
        matches!(self, Self::Switcher(_))
    }

    #[must_use]
    pub const fn switcher(&self) -> Option<&PaneSwitcher> {
        match self {
            Self::Switcher(tree) => Some(tree),
            _ => None,
        }
    }

    #[must_use]
    pub const fn chrome_overlay(&self) -> Option<crate::ui::tabbar::ChromeOverlay<'_>> {
        match self {
            Self::RenamingTab(s) => Some(crate::ui::tabbar::ChromeOverlay::Rename(s.as_str())),
            _ => None,
        }
    }

    pub fn draw_dirty(&mut self, compositor: &mut Compositor, theme: &Theme) {
        if let Self::Switcher(tree) = self
            && crate::ui::compositor::Widget::is_dirty(tree)
        {
            crate::ui::compositor::Widget::draw(tree, compositor, theme);
        }
    }
}

/// Scoped layout/chrome invalidation level after a workspace or focus mutation.
#[derive(Clone, Copy)]
pub(super) enum LayoutEffect {
    /// Only chrome (split dividers, tab bar, title) needs re-diffing.
    ChromeOnly,
    /// Tab tree geometry changed; notify panes and redraw if that tab is active.
    TabGeometry(usize),
}

pub struct Session {
    pub(crate) workspace: Workspace,
    pub(crate) screen_cols: u16,
    pub(crate) screen_rows: u16,
    pub(crate) needs_render: bool,
    pub(crate) compositor: Compositor,
    pub(crate) display: Display,
    loop_handle: LoopHandle<'static, Session>,
    pub(crate) tab_bar: TabBar,
    pub(crate) host: HostInfo,
    pub(crate) should_exit: bool,
    pub(crate) clipboard: crate::input::clipboard::Clipboard,
    pub(crate) interaction: InteractionMode,
    /// Bracketed-paste framing and 25 ms retry timer (`crate::input::paste`).
    pub(crate) paste: crate::input::paste::Paste,
    /// Reusable scratch buffer for PTY reads.
    pty_buf: Vec<u8>,
    /// Total PTY bytes ingested across the session.
    pub(crate) bytes_ingested: usize,
    /// Whether the previous tick hit `MAX_PTY_READS_PER_TICK` and yielded early.
    pub(crate) pty_yielded: bool,
    /// Frame-pacing scheduler for render debouncing.
    pub(crate) scheduler: FrameScheduler,
    /// Configurable scheduler and PTY drain tuning parameters.
    pub(crate) perf: PerformanceConfig,
    /// Active visual theme palette across all smux UI elements.
    pub(crate) theme: Theme,
    pub(crate) attention: crate::mux::attention::Attention,
    pub(crate) features: crate::config::FeaturePolicy,
    spawn_shells: bool,
    /// Timestamp of the last stdin input, used for hybrid idle `epoll_wait` timeout.
    pub(crate) last_input_at: Option<std::time::Instant>,
    /// Start timestamp for a pending `Esc` (`0x1b`) prefix awaiting `ESCAPE_TIMEOUT`.
    pub(crate) esc_pending_since: Option<std::time::Instant>,
    pub(crate) cell_px: CellPx,
    pub(crate) keys: KeyEngine,
}

impl Session {
    /// Consume bracketed-paste framing from a host-stdin chunk (owner:
    /// `crate::input::paste`). Returns `None` for untouched fast-path chunks and
    /// the KEYPATH bytes otherwise; confirmed paste units are delivered to
    /// the active pane in stream order along the way.
    pub fn ingest_stdin(&mut self, chunk: &[u8]) -> Option<Vec<u8>> {
        if !self.features.bracketed_paste() {
            return None;
        }
        let framed = self.paste.ingest(chunk)?;
        if framed.spans.is_empty() {
            return Some(framed.bytes);
        }
        // Linear buffer -> ordered keypath reduction, delivering each
        // confirmed span as it is reached.
        let mut keys = Vec::with_capacity(framed.bytes.len());
        let mut pos = 0usize;
        for sp in &framed.spans {
            keys.extend_from_slice(&framed.bytes[pos..sp.start as usize]);
            self.deliver_paste(&framed.bytes[sp.start as usize..sp.end as usize]);
            pos = sp.end as usize;
        }
        keys.extend_from_slice(&framed.bytes[pos..]);
        Some(keys)
    }
    #[must_use]
    /// Creates a new [`Pane`] with an allocated scrollback ring buffer and VTE grid.
    ///
    /// # Errors
    /// Returns an `io::Error` if allocating the `memfd`-backed scrollback [`Buffer`] fails.
    pub fn new(
        loop_handle: LoopHandle<'static, Session>,
        stdout_fd: OwnedFd,
        cols: u16,
        rows: u16,
        sock_path: String,
    ) -> Self {
        let compositor = Compositor::new(cols as usize, rows as usize);
        let spawn_shells = !sock_path.is_empty();
        Self {
            workspace: Workspace::new(),
            screen_cols: cols,
            screen_rows: rows,
            needs_render: true,
            compositor,
            display: Display::new(stdout_fd),
            loop_handle,
            tab_bar: TabBar::new(TabBarPosition::Bottom),
            host: HostInfo::detect(sock_path),
            should_exit: false,
            clipboard: crate::input::clipboard::Clipboard::default(),
            interaction: InteractionMode::Normal,
            paste: crate::input::paste::Paste::new(),
            pty_buf: vec![0u8; 65536],
            bytes_ingested: 0,
            pty_yielded: false,
            scheduler: FrameScheduler::default(),
            perf: PerformanceConfig::default(),
            theme: Theme::default(),
            attention: crate::mux::attention::Attention::new(),
            features: crate::config::FeaturePolicy::default(),
            spawn_shells,
            last_input_at: None,
            esc_pending_since: None,
            cell_px: CellPx::DEFAULT,
            keys: KeyEngine::default(),
        }
    }

    pub fn enable_shell_spawn(&mut self) {
        self.spawn_shells = true;
    }

    pub fn set_cell_px(&mut self, cell_px: CellPx) {
        self.cell_px = cell_px;
        self.workspace.set_cell_px(cell_px);
    }

    /// Applies consolidated startup/runtime configuration (theme, tab bar, perf,
    /// keybindings, and runtime feature policies).
    pub fn apply_config(&mut self, cfg: crate::config::Config) {
        let (theme, tab_bar_pos, perf, keys, features) = cfg.take_parts();
        let scheme = if theme.name == "light" {
            crate::vte::ColorScheme::Light
        } else {
            crate::vte::ColorScheme::Dark
        };
        let pos_changed = self.tab_bar.position() != tab_bar_pos;
        self.theme = theme;
        self.workspace.set_color_scheme(scheme);
        self.tab_bar.set_position(tab_bar_pos);
        if pos_changed {
            self.workspace.resize_all(self.workspace_rect());
        }
        self.perf = perf;
        self.scheduler.apply_config(perf);
        self.keys = keys;
        self.esc_pending_since = None;
        self.features = features;
        self.attention.set_policy(
            features.bell(),
            features.notifications(),
            features.osc_7501(),
        );
        self.invalidate_all();
    }

    #[inline]
    #[must_use]
    pub fn screen_rect(&self) -> Rect {
        Rect::new(0, 0, self.screen_cols, self.screen_rows)
    }

    #[inline]
    #[must_use]
    pub const fn should_exit(&self) -> bool {
        self.should_exit
    }

    #[inline]
    #[must_use]
    pub const fn bytes_ingested(&self) -> usize {
        self.bytes_ingested
    }

    #[inline]
    #[must_use]
    pub const fn batch_drain_iters(&self) -> usize {
        self.perf.batch_drain_iters
    }

    #[inline]
    #[must_use]
    pub const fn theme_name(&self) -> &'static str {
        self.theme.name
    }

    #[inline]
    #[must_use]
    pub const fn tab_bar_position(&self) -> crate::ui::tabbar::TabBarPosition {
        self.tab_bar.position()
    }

    /// Clones the paste-flush timer descriptor so the event loop can arm it.
    ///
    /// # Errors
    /// Returns an `io::Error` if duplicating the timer descriptor fails.
    pub fn clone_paste_flush_fd(&self) -> io::Result<OwnedFd> {
        self.paste.try_clone_flush_fd()
    }

    /// Computes the next `epoll_wait` dispatch timeout and resets the PTY yield flag.
    pub fn next_dispatch_timeout(&mut self) -> Option<std::time::Duration> {
        const ESCAPE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(20);
        let recently_active = self
            .last_input_at
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(200));
        let base = if self.pty_yielded {
            Some(std::time::Duration::ZERO)
        } else if self.needs_render || recently_active {
            Some(self.perf.batch_debounce())
        } else {
            None
        };
        let esc = self
            .esc_pending_since
            .map(|t| ESCAPE_TIMEOUT.saturating_sub(t.elapsed()));
        let timeout = match (base, esc) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        self.pty_yielded = false;
        timeout
    }

    /// Flushes a lone buffered `Esc` (`0x1b`) prefix to the active pane once
    /// `escape-time` (20 ms) elapses, so `Esc` followed by `p`/`1..9` in Vim/Neovim
    /// never triggers `A-*` tab/pane bindings.
    pub fn flush_expired_esc(&mut self, now: std::time::Instant) {
        const ESCAPE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(20);
        let Some(since) = self.esc_pending_since else {
            return;
        };
        if now.saturating_duration_since(since) >= ESCAPE_TIMEOUT {
            self.esc_pending_since = None;
            if let Some(bytes) = self.keys.flush_pending_esc() {
                self.write_esc_bytes(&bytes);
            }
        }
    }

    /// Evaluates whether a pending render should run now or wait for coalescing.
    pub fn evaluate_render(&mut self, now: std::time::Instant) -> Option<FlushMode> {
        if !self.needs_render {
            return None;
        }
        let is_syncing = self
            .workspace
            .active_pane()
            .is_some_and(|p| p.grid.modes().sync_output());
        Some(self.scheduler.evaluate(now, is_syncing))
    }

    /// Renders a frame and notifies the pacing scheduler on completion.
    ///
    /// # Errors
    /// Returns an `io::Error` if flushing frame output fails.
    pub fn finish_render(&mut self, now: std::time::Instant) -> io::Result<()> {
        self.render_frame()?;
        self.scheduler.on_render_complete(now);
        Ok(())
    }

    /// The single screen/chrome/content split (docs/65 Rule 6). Every pane
    /// rect, PTY size, and render clip derives from `content`; the bar's own
    /// row derives from `chrome`. Call sites must not re-derive `rows - 1`.
    #[inline]
    #[must_use]
    pub fn layout(&self) -> ScreenLayout {
        self.tab_bar.position().layout(GridSize::new(
            self.screen_cols as usize,
            self.screen_rows as usize,
        ))
    }

    /// Rows/columns pane content may occupy.
    #[inline]
    #[must_use]
    pub fn workspace_rect(&self) -> Rect {
        self.layout().content
    }

    /// The row(s) owned by the tab bar chrome.
    #[inline]
    #[must_use]
    pub fn tab_bar_rect(&self) -> Rect {
        self.layout().chrome
    }

    fn create_pane(
        &mut self,
        pane_id: u32,
        child_pid: u32,
        pty_master: OwnedFd,
        rect: Rect,
    ) -> io::Result<Pane> {
        let viewport = Viewport::new(rect.x, rect.y, rect.width, rect.height);
        let mut pane = Pane::new(pane_id, child_pid, pty_master, viewport, 2000)?;
        pane.set_cell_px(self.cell_px);
        self.register_pane(&mut pane)?;
        Ok(pane)
    }

    fn spawn_shell(&self, pane_id: u32, tab_id: u32, size: GridSize) -> io::Result<(u32, OwnedFd)> {
        let pair = crate::mux::pty::open_pty(size)?;
        let cwd = self.active_pane_cwd();
        let child_pid = crate::mux::pty::spawn_login_shell(
            pair.slave,
            &self.host.sock_path,
            pane_id,
            tab_id,
            cwd.as_deref(),
        )?;
        Ok((child_pid, pair.master))
    }

    /// Creates a new tab and, when a control socket is configured, spawns a login shell pane in it.
    ///
    /// # Errors
    /// Returns an `io::Error` if PTY creation, login-shell spawning, or calloop registration fails.
    pub fn new_tab(&mut self, title: Option<&str>) -> io::Result<u32> {
        // Monotonic, NOT `len + 1`: closing a tab must never recycle an id
        // that another tab (or a stale IPC target) still refers to.
        let new_tab_id = self.workspace.alloc_tab_id();
        let default_title = format!("#{new_tab_id}");
        let tab_title = title.unwrap_or(&default_title).to_string();
        let mut tab = Tab::new(new_tab_id, tab_title);

        let workspace = self.workspace_rect();

        if self.spawn_shells {
            let pane_id = self.workspace.alloc_pane_id();
            let (child_pid, master) =
                self.spawn_shell(pane_id, new_tab_id, workspace.grid_size())?;
            let pane = self.create_pane(pane_id, child_pid, master, workspace)?;
            tab.place_initial_pane(pane, workspace);
        }

        let tab_idx = self.workspace.push_tab(tab);
        self.switch_tab(tab_idx);

        log::debug!("Created new tab id {new_tab_id} (idx {tab_idx})");
        Ok(new_tab_id)
    }

    pub fn rename_active_tab(&mut self, title: String) {
        self.workspace.rename_active_tab(title);
        self.tab_bar.mark_dirty();
        self.update_window_title();
        self.needs_render = true;
    }

    pub fn switch_tab_id(&mut self, tab_id: u32) -> bool {
        let Some(pos) = self.workspace.tab_idx_by_id(tab_id) else {
            return false;
        };
        self.switch_tab(pos);
        true
    }

    /// Closes `tab_id` (or active tab when `None`).
    ///
    /// # Errors
    /// Returns an error string when only one tab remains or `tab_id` does not exist.
    pub fn close_tab_id(&mut self, tab_id: Option<u32>) -> Result<(), &'static str> {
        if self.workspace.tab_count() <= 1 {
            return Err("cannot close last tab");
        }
        let target_id = tab_id.unwrap_or_else(|| self.workspace.active_tab().id);
        let Some(pos) = self.workspace.tab_idx_by_id(target_id) else {
            return Err("tab not found");
        };
        self.close_tab(pos);
        Ok(())
    }

    /// Switches active UI theme palette and notifies panes supporting color-scheme reporting.
    ///
    /// # Errors
    /// Returns an error string if `name` is not a built-in theme name.
    pub fn set_theme(&mut self, name: &str) -> Result<&'static str, &'static str> {
        let Some(theme) = Theme::from_name(name) else {
            return Err("unknown theme name");
        };
        let scheme = if theme.name == "light" {
            crate::vte::ColorScheme::Light
        } else {
            crate::vte::ColorScheme::Dark
        };
        self.theme = theme;
        self.workspace.set_color_scheme(scheme);
        self.invalidate_all();
        self.needs_render = true;
        Ok(self.theme.name)
    }

    /// Resolves and focuses a pane/tab matching `query` (by ID, title, or process name).
    ///
    /// # Errors
    /// Returns an error string if no target matches `query`.
    pub fn focus_target(&mut self, query: &str) -> Result<crate::mux::workspace::FocusMatch, String> {
        let Some(hit) = self.workspace.find_focus_target(query) else {
            return Err(format!("target '{query}' not found"));
        };
        let tab_idx = match &hit {
            crate::mux::workspace::FocusMatch::Pane { tab_idx, .. }
            | crate::mux::workspace::FocusMatch::Tab { tab_idx, .. }
            | crate::mux::workspace::FocusMatch::Process { tab_idx, .. } => *tab_idx,
        };
        self.switch_tab(tab_idx);
        self.close_switcher();
        self.needs_render = true;
        Ok(hit)
    }

    pub fn copy_to_clipboard(&mut self, text: &str) {
        if let Some(osc52) = self.clipboard.copy(text) {
            self.display.emit(osc52.as_bytes());
        }
    }

    pub fn redraw(&mut self) {
        self.compositor.force_full_redraw();
        self.invalidate_all();
    }

    pub fn invalidate_all(&mut self) {
        self.compositor.invalidate_pixels();
        for r in 0..self.screen_rows as usize {
            let row = self.compositor.front_row_mut(r);
            for cell in row.iter_mut() {
                *cell = TerminalCell::default();
            }
        }
        self.workspace.invalidate_active_panes();
        self.compositor.mark_all_dirty();
        self.tab_bar.mark_dirty();
        self.needs_render = true;
    }

    /// Applies a scoped layout/chrome invalidation effect without over-clearing background tabs.
    pub(super) fn apply_layout_effect(&mut self, effect: LayoutEffect) {
        match effect {
            LayoutEffect::ChromeOnly => {
                self.tab_bar.mark_dirty();
                self.needs_render = true;
            }
            LayoutEffect::TabGeometry(tab_idx) => {
                if tab_idx == self.workspace.active_tab_idx() {
                    self.invalidate_all();
                } else {
                    self.tab_bar.mark_dirty();
                    self.needs_render = true;
                }
            }
        }
    }

    pub fn switch_tab(&mut self, idx: usize) {
        if let Some((prev_pane, next_pane)) = self.workspace.switch_tab(idx) {
            self.update_pane_focus(prev_pane, next_pane);
            self.invalidate_all();
            self.update_window_title();
            log::debug!(
                "Switched to tab idx {} (id {})",
                idx,
                self.workspace.active_tab().id
            );
        }
    }

    pub fn switch_last_tab(&mut self) {
        if let Some(idx) = self.workspace.last_tab_idx() {
            self.switch_tab(idx);
        }
    }

    /// Sets the outer terminal emulator window title via OSC 2.
    /// Emits `\x1b]2;smux: <title> (<tty>)\x07`, which Wayland and X11 compositors
    /// (Niri, Sway, Hyprland, River, `KWin`) display in window switchers (srun).
    pub fn update_window_title(&mut self) {
        let title = &self.workspace.active_tab().title;
        self.display.set_title(title, self.host.tty.as_deref());
    }

    pub fn close_tab(&mut self, idx: usize) -> bool {
        if self.workspace.tab_count() <= 1 {
            return false;
        }
        let was_active = idx == self.workspace.active_tab_idx();
        let Some((tab, new_idx)) = self.workspace.remove_tab(idx) else {
            return false;
        };
        for (_, pane) in tab.into_panes() {
            self.unregister_pane(&pane);
        }
        if was_active {
            let next_pane = self.workspace.active_tab().active_pane_id();
            self.update_pane_focus(0, next_pane);
            self.invalidate_all();
            self.update_window_title();
        } else {
            self.workspace.switch_tab(new_idx);
            self.apply_layout_effect(LayoutEffect::ChromeOnly);
        }
        log::debug!("Closed tab idx {idx}, new active tab idx {new_idx}");
        true
    }

    pub fn resize_pane(&mut self, dir: ResizeDirection, delta: u16) {
        if self.workspace.active_tab_mut().resize_pane(dir, delta) {
            self.apply_layout_effect(LayoutEffect::TabGeometry(self.workspace.active_tab_idx()));
        }
    }

    pub fn handle_resize(&mut self, new_cols: u16, new_rows: u16) {
        if new_cols == 0 || new_rows == 0 {
            return;
        }
        self.screen_cols = new_cols;
        self.screen_rows = new_rows;
        self.compositor = Compositor::new(new_cols as usize, new_rows as usize);
        self.display.invalidate_cursor();

        let new_bounds = self.workspace_rect();
        self.workspace.resize_all(new_bounds);
        self.invalidate_all();
    }

    #[must_use]
    pub fn active_pane_size(&self) -> (u16, u16) {
        if let Some(pane) = self.workspace.active_pane() {
            pane.size()
        } else {
            let workspace = self.workspace_rect();
            (workspace.width, workspace.height)
        }
    }

    #[must_use]
    pub fn active_pane_cwd(&self) -> Option<std::path::PathBuf> {
        self.workspace.active_pane_cwd()
    }

    fn register_pane(&mut self, pane: &mut Pane) -> io::Result<()> {
        let pane_id = pane.id;
        let child_pid = pane.pty.pid;
        let raw_fd = pane.pty.master.as_raw_fd();

        let source = Generic::new(
            unsafe { BorrowedFd::borrow_raw(raw_fd) },
            Interest::READ,
            Mode::Level,
        );

        let token = self
            .loop_handle
            .insert_source(source, move |_readiness, _fd, session| {
                session.handle_pty_read(pane_id);
                Ok(PostAction::Continue)
            })
            .map_err(|_e| io::Error::other("Failed to register PTY with calloop"))?;

        pane.signals.token = Some(token);
        // pane.token = Some(token);

        if child_pid > 0
            && let Some(pid) = Pid::from_raw(i32::try_from(child_pid).unwrap_or(-1))
            && let Ok(pfd) = rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::NONBLOCK)
        {
            let pidfd_source = Generic::new(pfd, Interest::READ, Mode::Level);

            pane.signals.pidfd_token = self
                .loop_handle
                .insert_source(pidfd_source, move |_readiness, _fd, session| {
                    log::info!(
                        "pidfd signaled exit for child_pid {child_pid} in pane_id {pane_id}"
                    );
                    session.handle_child_exit(pane_id);
                    Ok(PostAction::Remove)
                })
                .ok();
        }
        self.workspace.track_pid(child_pid, pane_id);
        Ok(())
    }

    fn unregister_pane(&mut self, pane: &Pane) {
        self.workspace.untrack_pid(pane.pty.pid);
        pane.signals.unregister(&mut self.loop_handle);
    }

    /// Emits `FocusOut` (\x1b[O) to previous pane and `FocusIn` (\x1b[I) to newly focused pane
    /// if DEC Mode 1004 (Focus Reporting) was requested by child applications (e.g. Neovim, fish).
    pub fn update_pane_focus(&mut self, prev_pane_id: u32, next_pane_id: u32) {
        if prev_pane_id == next_pane_id {
            return;
        }
        if let Some(prev) = self.workspace.pane(prev_pane_id) {
            prev.notify_focus(false);
        }
        if let Some(next) = self.workspace.pane(next_pane_id) {
            next.notify_focus(true);
        }
    }

    /// Inserts a newly spawned pane into the active tab and registers its event-loop sources.
    ///
    /// # Errors
    /// Returns an `io::Error` if scrollback allocation or calloop source registration fails.
    pub fn add_pane(
        &mut self,
        child_pid: u32,
        pty_master: OwnedFd,
        viewport: Viewport,
    ) -> io::Result<u32> {
        let pane_id = self.workspace.alloc_pane_id();
        let rect = viewport.bound();
        let pane = self.create_pane(pane_id, child_pid, pty_master, rect)?;

        let _ = self.workspace.insert_pane_in_active_tab(pane, rect);
        self.invalidate_all();

        Ok(pane_id)
    }

    /// Opens a PTY + login shell and splits the active pane along `axis`.
    ///
    /// # Errors
    /// Returns an `io::Error` if PTY creation, login-shell spawning, or split fails.
    pub fn spawn_split(&mut self, axis: SplitAxis) -> io::Result<u32> {
        let (active_w, active_h) = self.active_pane_size();
        let size = axis.second_pane_size(GridSize::new(active_w as usize, active_h as usize));
        let tab_id = self.workspace.active_tab().id;
        let new_id = self.workspace.next_pane_id();
        let (child_pid, master) = self.spawn_shell(new_id, tab_id, size)?;
        self.split_pane(child_pid, axis, master)
    }

    /// Splits the active pane along `axis` and inserts a new pane for `pty_master`.
    ///
    /// # Errors
    /// Returns an `io::Error` if BSP splitting fails, scrollback allocation fails, or calloop registration fails.
    pub fn split_pane(
        &mut self,
        child_pid: u32,
        axis: SplitAxis,
        pty_master: OwnedFd,
    ) -> io::Result<u32> {
        let new_pane_id = self.workspace.alloc_pane_id();
        let r2 = self.workspace.split(new_pane_id, axis)?;
        let new_pane = self.create_pane(new_pane_id, child_pid, pty_master, r2)?;

        self.workspace.insert_split(new_pane);
        // Both the split target and the new pane got new cell rects.
        self.apply_layout_effect(LayoutEffect::TabGeometry(self.workspace.active_tab_idx()));

        Ok(new_pane_id)
    }

    pub fn toggle_zoom(&mut self) {
        let workspace = self.workspace_rect();
        if self.workspace.toggle_zoom(workspace) {
            self.apply_layout_effect(LayoutEffect::TabGeometry(self.workspace.active_tab_idx()));
        }
    }

    fn finish_pane_focus(&mut self, prev_id: u32, next_id: u32, was_zoomed: bool) {
        self.update_pane_focus(prev_id, next_id);
        let effect = if was_zoomed {
            LayoutEffect::TabGeometry(self.workspace.active_tab_idx())
        } else {
            LayoutEffect::ChromeOnly
        };
        self.apply_layout_effect(effect);
    }

    pub fn focus_next_pane(&mut self) {
        let was_zoomed = self.workspace.is_zoomed();
        if let Some((prev_id, next_id)) = self.workspace.focus_next_pane() {
            self.finish_pane_focus(prev_id, next_id, was_zoomed);
            log::debug!("Switched active pane focus to {next_id}");
        }
    }

    pub fn focus_direction(&mut self, dir_x: i32, dir_y: i32) {
        let was_zoomed = self.workspace.is_zoomed();
        if let Some((prev_id, id)) = self.workspace.focus_direction(dir_x, dir_y) {
            self.finish_pane_focus(prev_id, id, was_zoomed);
        }
    }

    /// Close a pane inside a known tab index, updating layout and exit state.
    fn close_pane_in_tab(&mut self, tab_idx: usize, pane_id: u32) {
        // Remove pane and its calloop event source tokens
        let (removed, next_active, tab_empty) = self.workspace.remove_pane_in_tab(tab_idx, pane_id);
        if let Some(pane) = removed {
            self.unregister_pane(&pane);
        }

        // Empty tab handling
        if tab_empty {
            if self.workspace.tab_count() > 1 {
                if !self.close_tab(tab_idx) {
                    log::warn!("close_tab({tab_idx}) returned false");
                }
            } else {
                self.should_exit = true;
                log::info!("Last pane exited in last tab, exiting smux");
            }
        } else if tab_idx == self.workspace.active_tab_idx() {
            self.invalidate_all();
        }

        // Safety net: all tabs empty → exit even if close_tab failed
        if !self.should_exit && self.workspace.all_empty() {
            self.should_exit = true;
            log::info!("All tabs empty, exiting smux");
        }

        self.update_pane_focus(pane_id, next_active);
    }

    pub fn remove_pane(&mut self, pane_id: u32) {
        let Some(tab_idx) = self.workspace.locate_pane(pane_id) else {
            log::warn!("remove_pane: pane_id {pane_id} not found");
            return;
        };
        self.close_pane_in_tab(tab_idx, pane_id);
    }

    /// Invoked when a child shell process terminates (via pidfd readable event).
    /// Sends SIGHUP and SIGCONT to the process group to terminate any orphaned background
    /// daemons (e.g. npm, cargo watch, ssh) holding open the slave PTY, reaps the
    /// zombie, and collapses the split immediately.
    pub fn handle_child_exit(&mut self, pane_id: u32) {
        let child_pid = self.workspace.pane(pane_id).map(|p| p.pty.pid);

        if let Some(pid_raw) = child_pid
            && let Some(pid) = Pid::from_raw(i32::try_from(pid_raw).unwrap_or(-1))
        {
            let _ = kill_process_group(pid, Signal::HUP);
            let _ = kill_process_group(pid, Signal::CONT);
            let _ = waitpid(Some(pid), WaitOptions::NOHANG);
        }

        self.remove_pane(pane_id);
    }

    /// Force-close a pane: SIGKILL its entire process group, then close it.
    /// Children are spawned via `setsid()` + `TIOCSCTTY` (see `pty.rs`), so the
    /// shell is the leader of its own session/process group and `child_pid` is
    /// also the pgid — killing the group takes down hung fish jobs (e.g. a shell
    /// stuck waiting on background jobs after `exit`) along with the shell.
    pub fn force_close_pane(&mut self, pane_id: u32) {
        let Some(tab_idx) = self.workspace.locate_pane(pane_id) else {
            log::warn!("force_close_pane: pane_id {pane_id} not found");
            return;
        };
        if let Some(child_pid) = self.workspace.pane(pane_id).map(|p| p.pty.pid) {
            // ESRCH just means the group already exited; ignore it.
            if let Some(pid) = Pid::from_raw(i32::try_from(child_pid).unwrap_or(-1))
                && let Err(err) = kill_process_group(pid, Signal::KILL)
            {
                log::debug!("force_close_pane: killpg({child_pid}) failed: {err}");
            }
        }
        self.close_pane_in_tab(tab_idx, pane_id);
    }

    /// Stashes the active pane into the session background pool.
    ///
    /// # Errors
    /// Returns an error string if no pane can be stashed.
    pub fn stash_pane(&mut self) -> Result<u32, String> {
        let (active_tab_idx, target_pane_id) = self.workspace.validate_stash()?;
        let (origin_axis, close_empty) =
            self.workspace.stash_pane_at(active_tab_idx, target_pane_id);
        if close_empty {
            self.close_tab(active_tab_idx);
        }
        self.invalidate_all();
        self.needs_render = true;
        log::info!(
            "Stashed pane #{target_pane_id} into session background pool (origin_axis: {origin_axis:?})"
        );
        Ok(target_pane_id)
    }

    /// Restore a previously stashed (hidden) pane back into the active tab or a new tab.
    ///
    /// # Errors
    /// Returns an error string if `pane_id` is not stashed.
    pub fn restore_pane(&mut self, pane_id: u32) -> Result<u32, String> {
        let bounds = self.workspace_rect();
        let prev_tabs = self.workspace.tab_count();
        self.workspace.restore_pane(pane_id, bounds)?;
        if self.workspace.tab_count() > prev_tabs {
            self.tab_bar.mark_dirty();
            self.update_window_title();
        }
        self.invalidate_all();
        self.needs_render = true;
        Ok(pane_id)
    }

    /// Toggle the active split axis between Horizontal and Vertical.
    ///
    /// # Errors
    /// Returns an error string if there is no active pane or [`BspArena::toggle_split_axis`] fails.
    pub fn flip_split(&mut self) -> Result<SplitAxis, String> {
        let new_axis = self.workspace.flip_split()?;
        self.apply_layout_effect(LayoutEffect::TabGeometry(self.workspace.active_tab_idx()));
        log::info!("Toggled active split axis to {new_axis:?}");
        Ok(new_axis)
    }

    /// Swap the active pane with its immediate sibling in the split tree.
    ///
    /// # Errors
    /// Returns an error string if there is no active pane or [`BspArena::swap_sibling`] fails.
    pub fn swap_pane(&mut self) -> Result<(), String> {
        let target_pane_id = self.workspace.swap_pane()?;
        self.apply_layout_effect(LayoutEffect::TabGeometry(self.workspace.active_tab_idx()));
        log::info!("Swapped sibling panes for active pane #{target_pane_id}");
        Ok(())
    }

    pub fn handle_pty_read(&mut self, pane_id: u32) {
        let Some((found_in_tab, drain)) =
            self.workspace
                .drain_pane(pane_id, &mut self.pty_buf, self.perf.max_pty_reads_per_tick)
        else {
            return;
        };

        let (bytes, yielded, closed) = match drain {
            Drain::Active { bytes, yielded } => (bytes, yielded, false),
            Drain::Closed { bytes } => (bytes, false, true),
        };

        if bytes > 0 {
            self.bytes_ingested += bytes;
            self.scheduler.on_pty_read(bytes);
            self.needs_render = true;
        }
        if yielded {
            self.pty_yielded = true;
        }

        if !found_in_tab {
            if closed {
                log::debug!("PTY closed for stashed pane_id {pane_id}");
                if let Some(removed) = self.workspace.remove_stashed(pane_id) {
                    self.unregister_pane(&removed.pane);
                }
                if self.interaction.is_switcher() {
                    self.open_switcher();
                }
            }
            return;
        }

        if closed {
            log::debug!("PTY closed for pane_id {pane_id}");
            self.remove_pane(pane_id);
        }

        // The child just produced output: it is likely also reading its input —
        // a free opportunity to drain pending paste output (no-op when idle).
        self.flush_pty_writes();
    }

    pub fn deliver_paste(&mut self, content: &[u8]) {
        let Some((pane_id, bracketed)) = self
            .workspace
            .active_pane()
            .map(|p| (p.id, p.grid.modes().bracketed_paste()))
        else {
            return;
        };
        if self.features.bracketed_paste() && bracketed {
            let mut frame = Vec::with_capacity(content.len() + 12);
            frame.extend_from_slice(PASTE_START);
            frame.extend_from_slice(content);
            frame.extend_from_slice(PASTE_END);
            log::debug!("paste delivered: {} bytes (bracketed)", frame.len());
            self.write_to_pane(pane_id, &frame);
        } else {
            log::debug!("paste delivered: {} bytes (plain)", content.len());
            self.write_to_pane(pane_id, content);
        }
    }

    /// Ordered non-blocking write to a pane's PTY. Anything the PTY cannot
    /// accept right now is staged in `pane.pending_out` and retried by the
    /// flush timer: never spins on `EAGAIN`, never blocks the event loop,
    /// never reorders behind later writes.
    pub fn write_to_pane(&mut self, pane_id: u32, data: &[u8]) {
        if self.workspace.write_to_pane(pane_id, data) == Some(true) {
            self.paste.arm_flush();
        }
    }

    /// Retry pending paste output on every pane; dispatched from the flush
    /// timerfd source. Disarms itself once everything is drained.
    pub fn flush_pty_writes(&mut self) {
        // Drain expirations unconditionally so Level-mode readiness clears
        // (an expiration already elapsed stays readable until read, even after
        // the timer is disarmed).
        self.paste.take_flush_expirations();
        if !self.paste.is_flush_armed() {
            return;
        }
        if !self.workspace.flush_pty_writes() {
            self.paste.disarm_flush();
        }
    }

    /// Reap all exited children non-blockingly as a safety net for when the PTY
    /// master does not report EOF/EIO (e.g. a backgrounded job still holds the
    /// slave fd open). Called on SIGCHLD.
    pub fn reap_children(&mut self) {
        // Reap all exited children non-blockingly as a safety net for when the PTY
        // master does not report EOF/EIO (e.g. a backgrounded job still holds the
        // slave fd open). Called on SIGCHLD.
        loop {
            match waitpid(None, WaitOptions::NOHANG) {
                Ok(Some((pid, _status))) => {
                    let pid_raw = u32::try_from(pid.as_raw_pid()).unwrap_or(0);
                    let _ = kill_process_group(pid, Signal::HUP);
                    let _ = kill_process_group(pid, Signal::CONT);

                    if let Some(pane_id) = self.workspace.take_pane_for_pid(pid_raw) {
                        self.remove_pane(pane_id);
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod session_tests;
