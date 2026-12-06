use rustix::process::{Pid, Signal, WaitOptions, kill_process_group, waitpid};
use std::collections::HashMap;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};

use crate::bsp::{BspArena, CellPx, GridSize, Pos, Rect, ResizeDirection, SplitAxis};
use crate::cell::TerminalCell;
use crate::choose_tree::{
    ChooseTreeEntry, ChooseTreeState, ChooseTreeTarget, get_pane_process_name,
};
use crate::compositor::{Compositor, Viewport, Widget};
use crate::copy_mode::CopyModeState;
use crate::cursor::{CursorShape, CursorStyle, PhysicalCursor};
use crate::geom::ScreenLayout;
use crate::mouse::{MouseButton, MouseEvent, MouseEventKind, virtualize_mouse_for_pane};
use crate::attention;
use crate::osc_7501::{Attention, PaneRecordStore};
use crate::ipc::ControlCommand;
use crate::paste::{PASTE_END, PASTE_START};
use crate::pen::Pen;
use crate::render_policy::RenderGovernor;
use crate::ring::Buffer;
use crate::simd::{RenderExtras, diff_and_render_rows_with_extras};
use crate::sink::{FrameBuffer, FrameScope, HostStdout};
use crate::tabbar::{TabBar, TabBarAction, TabBarPosition};
use crate::theme::Theme;
use crate::tree_event::TreeEvent;
use crate::vte::{HostEvent, PaneGrid, VteDispatcher};

pub struct Pane {
    pub id: u32,
    pub child_pid: u32,
    pub pty_master: OwnedFd,
    pub token: Option<RegistrationToken>,
    pub pidfd_token: Option<RegistrationToken>,
    pub buffer: Buffer,
    pub viewport: Viewport,
    pub program_status: PaneRecordStore,
    pub copy_mode: Option<CopyModeState>,
    pub grid: PaneGrid,
    pub parser: crate::parser::SmuxParser,
    pub cell_px: CellPx,
    /// Paste output staged when a large delivery hit EAGAIN on the non-blocking PTY;
    /// drained on event-loop writability retries so large pastes are never truncated.
    pub pending_out: Vec<u8>,
}

impl Pane {
    pub fn new(
        id: u32,
        child_pid: u32,
        pty_master: OwnedFd,
        viewport: Viewport,
        scrollback_limit: usize,
    ) -> io::Result<Self> {
        let buffer = Buffer::new(scrollback_limit, viewport.width as usize)?;
        let pty_raw_fd = pty_master.as_raw_fd();
        let grid = PaneGrid::new(viewport.rect().grid_size(), pty_raw_fd);
        let parser = crate::parser::SmuxParser::new();
        Ok(Self {
            id,
            child_pid,
            pty_master,
            token: None,
            pidfd_token: None,
            buffer,
            viewport,
            program_status: PaneRecordStore::new(),
            copy_mode: None,
            grid,
            parser,
            cell_px: CellPx::DEFAULT,
            pending_out: Vec::new(),
        })
    }

    #[inline(always)]
    pub fn notify_focus(&self, focused: bool) {
        if self.grid.modes().focus_reporting() {
            let seq: &[u8] = if focused { b"\x1b[I" } else { b"\x1b[O" };
            let _ = rustix::io::write(&self.pty_master, seq);
        }
    }

    #[inline(always)]
    pub fn content_rect(&self) -> Rect {
        self.viewport.rect()
    }

    pub fn sync_pty_winsize(&self, rect: Rect) {
        let (ws_xpixel, ws_ypixel) = self.cell_px.pane_pixels(rect);
        let child_ws = rustix::termios::Winsize {
            ws_row: rect.height,
            ws_col: rect.width,
            ws_xpixel,
            ws_ypixel,
        };
        let _ = rustix::termios::tcsetwinsize(&self.pty_master, child_ws);
    }

    pub fn set_cell_px(&mut self, cell_px: CellPx) {
        self.cell_px = cell_px;
        self.grid.set_cell_px(cell_px);
        self.sync_pty_winsize(self.content_rect());
    }

    pub fn apply_rect(&mut self, rect: Rect) {
        self.viewport.set_rect(rect);
        self.grid.resize(rect.grid_size(), &mut self.buffer);
        self.sync_pty_winsize(rect);
    }

    pub fn scroll_up(&mut self, lines: usize) {
        if self.copy_mode.is_none() {
            self.copy_mode = Some(CopyModeState::new(
                self.viewport.cursor_col as usize,
                self.viewport.cursor_row as usize,
            ));
        }
        let head = self.buffer.head();
        let total_lines = head + self.grid.height();
        let vh = self.viewport.height as usize;
        let max_scroll = total_lines.saturating_sub(vh);
        self.viewport.scroll_offset = (self.viewport.scroll_offset + lines).min(max_scroll);
        if let Some(cm) = &mut self.copy_mode {
            cm.scroll_offset = self.viewport.scroll_offset;
        }
        self.viewport.damage.mark_all(self.grid.height());
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.viewport.scroll_offset = self.viewport.scroll_offset.saturating_sub(lines);
        if let Some(cm) = &mut self.copy_mode {
            cm.scroll_offset = self.viewport.scroll_offset;
        }
        if self.viewport.scroll_offset == 0
            && self
                .copy_mode
                .as_ref()
                .map_or(true, |cm| cm.selection_anchor.is_none())
        {
            self.copy_mode = None;
        }
        self.viewport.damage.mark_all(self.viewport.height as usize);
    }

    pub fn exit_scrollback(&mut self) {
        self.viewport.scroll_offset = 0;
        self.copy_mode = None;
        self.viewport.damage.mark_all(self.viewport.height as usize);
    }

    #[inline(always)]
    pub fn viewport_row_to_abs_line(&self, r: usize) -> usize {
        let head = self.buffer.head();
        let scroll_offset = self.viewport.scroll_offset;
        let vh = self.viewport.height as usize;
        let total_lines = head + self.grid.height();
        let start_line = total_lines.saturating_sub(vh + scroll_offset);
        start_line + r
    }

    #[inline(always)]
    pub fn get_abs_line_cells(&self, abs_line: usize) -> &[TerminalCell] {
        let head = self.buffer.head();
        if abs_line < head {
            self.buffer.get_line(abs_line)
        } else {
            let grid_row = abs_line - head;
            if grid_row < self.grid.height() {
                self.grid.row_cells(grid_row)
            } else {
                &[]
            }
        }
    }

    pub fn extract_selected_text(&self, start: (usize, usize), end: (usize, usize)) -> String {
        let (p1, p2) = if start.1 < end.1 || (start.1 == end.1 && start.0 <= end.0) {
            (start, end)
        } else {
            (end, start)
        };

        let mut lines = Vec::new();
        for abs_line in p1.1..=p2.1 {
            let row_cells = self.get_abs_line_cells(abs_line);
            let col_start = if abs_line == p1.1 { p1.0 } else { 0 };
            let col_end = if abs_line == p2.1 {
                (p2.0 + 1).min(row_cells.len())
            } else {
                row_cells.len()
            };
            // Whole-pair selection: a range ending on a wide primary would
            // otherwise yank half a glyph (docs/60 deferred item, resolved).
            let (col_start, col_end) = crate::cell::pair_closed_cols(row_cells, col_start, col_end);

            if col_start < col_end && col_start < row_cells.len() {
                let slice = &row_cells[col_start..col_end];
                lines.push(crate::copy_mode::extract_text_from_cells(slice));
            } else {
                lines.push(String::new());
            }
        }
        lines.join("\n")
    }

    pub fn extract_selected_cells(
        &self,
        start: (usize, usize),
        end: (usize, usize),
    ) -> Vec<TerminalCell> {
        let (p1, p2) = if start.1 < end.1 || (start.1 == end.1 && start.0 <= end.0) {
            (start, end)
        } else {
            (end, start)
        };

        let mut res = Vec::new();
        for abs_line in p1.1..=p2.1 {
            let row_cells = self.get_abs_line_cells(abs_line);
            let col_start = if abs_line == p1.1 { p1.0 } else { 0 };
            let col_end = if abs_line == p2.1 {
                (p2.0 + 1).min(row_cells.len())
            } else {
                row_cells.len()
            };

            if col_start < col_end && col_start < row_cells.len() {
                res.extend_from_slice(&row_cells[col_start..col_end]);
            }
        }
        res
    }
}

pub struct StashedPane {
    pub pane: Pane,
    pub origin_tab_id: u32,
    pub origin_axis: Option<SplitAxis>,
    pub stashed_at: std::time::Instant,
}

pub struct Tab {
    pub id: u32,
    pub title: String,
    pub panes: HashMap<u32, Pane>,
    pub active_pane_id: u32,
    pub bsp_arena: BspArena,
    pub zoomed_pane: Option<u32>,
}

impl Tab {
    pub fn new(id: u32, title: String) -> Self {
        Self {
            id,
            title,
            panes: HashMap::new(),
            active_pane_id: 0,
            bsp_arena: BspArena::empty(),
            zoomed_pane: None,
        }
    }

    pub fn sync_viewports(&mut self) {
        for (pane_id, rect) in self.bsp_arena.collect_leaf_rects() {
            if let Some(pane) = self.panes.get_mut(&pane_id) {
                pane.viewport.set_rect(rect);
            }
        }
    }

    pub fn apply_layout_and_notify_children(&mut self) {
        self.sync_viewports();
        for pane in self.panes.values_mut() {
            let rect = pane.content_rect();
            pane.apply_rect(rect);
        }
    }

    pub fn resize_active_pane(&mut self, dir: ResizeDirection, delta: u16) -> bool {
        if self.panes.len() <= 1 || self.zoomed_pane.is_some() {
            return false;
        }
        if self.bsp_arena.resize_pane(self.active_pane_id, dir, delta) {
            self.apply_layout_and_notify_children();
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SplitDragState {
    pub split_node_id: usize,
    pub axis: SplitAxis,
    pub bounds: Rect,
}

pub struct Session {
    pub tabs: Vec<Tab>,
    pub active_tab_idx: usize,
    pub screen_cols: u16,
    pub screen_rows: u16,
    pub next_pane_id: u32,
    /// Monotonic tab id allocator (id 1 is the initial tab).
    pub next_tab_id: u32,
    pub needs_render: bool,
    pub compositor: Compositor,
    pub physical_cursor: PhysicalCursor,
    pub pen: Pen,
    pub frame_buffer: FrameBuffer,
    pub host_stdout: HostStdout,
    pub loop_handle: LoopHandle<'static, Session>,
    pub bytes_ingested: usize,
    pub tab_bar: TabBar,
    pub sock_path: String,
    pub should_exit: bool,
    pub clipboard_buffer: String,
    pub tab_renaming: Option<String>,
    pub choose_tree: Option<ChooseTreeState>,
    pub split_drag: Option<SplitDragState>,
    /// Maps child process PID -> pane ID for SIGCHLD-based exit detection.
    /// This is a safety net for when the PTY master does not report EOF/EIO
    /// because the slave fd is still held open by a backgrounded child.
    pub pid_to_pane: HashMap<u32, u32>,
    /// Bracketed-paste framing lifecycle, owned by `crate::paste`
    /// (docs/65): linear stream bytes + span annotations, in-flight state
    /// internal to the framer.
    pub paste: crate::paste::PasteFramer,
    /// timerfd used to retry pending paste output every 25 ms; disarmed (zero interval) when idle.
    pub flush_tfd: OwnedFd,
    pub flush_armed: bool,
    /// Adaptive rendering governor for sub-millisecond typing latency and flood throttling.
    pub governor: RenderGovernor,
    /// Session-wide pool of stashed / parked background panes.
    pub stashed_panes: HashMap<u32, StashedPane>,
    /// Active visual theme palette across all smux UI elements.
    pub theme: Theme,
    /// Process ID of this smux multiplexer instance.
    pub pid: u32,
    /// Process ID of the parent terminal emulator (e.g. foot, alacritty).
    pub terminal_pid: u32,
    /// Controlling TTY path of the host terminal (e.g. "/dev/pts/0").
    pub tty: String,
    /// Reusable 64 KB read buffer for PTY master reads (avoids per-call stack zeroing).
    pub pty_read_buf: Vec<u8>,
    /// Set when `handle_pty_read` yields after hitting `MAX_PTY_READS_PER_TICK`.
    pub pty_yielded: bool,
    /// (tab_idx, pane_id) visible at the end of the previous rendered frame;
    /// lets the attention drain distinguish "bell while watched" from
    /// "bell arrived before focus arrived" (docs/62 §2.1).
    prev_active_key: Option<(usize, u32)>,
    /// Host-side mirror of pane-owned visual state that lives OUTSIDE the cell
    /// grid (docs/63 pattern applied to metadata): exactly what the outer
    /// terminal was last told. Per-frame diff-and-emit makes emission
    /// change-only, clears on focus switch, and needs no `format!` allocation.
    host_osc9: Option<(u8, u8)>,
    host_pointer: Option<Box<str>>,
    /// Timestamp of the last stdin input, used for hybrid idle `epoll_wait` timeout.
    pub last_input_at: Option<std::time::Instant>,
    pub cell_px: CellPx,
}

impl Session {
    /// Consume bracketed-paste framing from a host-stdin chunk (owner:
    /// `crate::paste`). Returns `None` for untouched fast-path chunks and
    /// the KEYPATH bytes otherwise; confirmed paste units are delivered to
    /// the active pane in stream order along the way.
    pub fn ingest_stdin(&mut self, chunk: &[u8]) -> Option<Vec<u8>> {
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
    pub fn new(
        loop_handle: LoopHandle<'static, Session>,
        stdout_fd: OwnedFd,
        cols: u16,
        rows: u16,
        sock_path: String,
    ) -> Self {
        let compositor = Compositor::new(cols as usize, rows as usize);
        let pid = std::process::id();
        let terminal_pid = rustix::process::getppid()
            .map(|p| p.as_raw_pid() as u32)
            .unwrap_or(0);
        let tty = std::fs::read_link("/proc/self/fd/0")
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| "unknown".to_string());
        Self {
            tabs: vec![Tab::new(1, "#1".to_string())],
            active_tab_idx: 0,
            screen_cols: cols,
            screen_rows: rows,
            next_pane_id: 1,
            next_tab_id: 2,
            needs_render: true,
            compositor,
            physical_cursor: PhysicalCursor::UNKNOWN,
            pen: Pen::DEFAULT,
            frame_buffer: FrameBuffer::with_capacity(65536),
            host_stdout: HostStdout::new(stdout_fd),
            loop_handle,
            bytes_ingested: 0,
            tab_bar: TabBar::new(TabBarPosition::Bottom),
            sock_path,
            should_exit: false,
            clipboard_buffer: String::new(),
            tab_renaming: None,
            choose_tree: None,
            split_drag: None,
            pid_to_pane: HashMap::new(),
            paste: crate::paste::PasteFramer::default(),
            flush_tfd: rustix::time::timerfd_create(
                rustix::time::TimerfdClockId::Monotonic,
                rustix::time::TimerfdFlags::NONBLOCK | rustix::time::TimerfdFlags::CLOEXEC,
            )
            .expect("timerfd_create failed"),
            flush_armed: false,
            governor: RenderGovernor::default(),
            stashed_panes: HashMap::new(),
            theme: Theme::default(),
            pid,
            terminal_pid,
            tty,
            pty_read_buf: vec![0u8; 65536],
            pty_yielded: false,
            prev_active_key: None,
            host_osc9: None,
            host_pointer: None,
            last_input_at: None,
            cell_px: CellPx::DEFAULT,
        }
    }

    pub fn set_cell_px(&mut self, cell_px: CellPx) {
        self.cell_px = cell_px;
        for tab in &mut self.tabs {
            for pane in tab.panes.values_mut() {
                pane.set_cell_px(cell_px);
            }
        }
    }

    #[inline(always)]
    pub fn screen_rect(&self) -> Rect {
        Rect::new(0, 0, self.screen_cols, self.screen_rows)
    }

    /// The single screen/chrome/content split (docs/65 Rule 6). Every pane
    /// rect, PTY size, and render clip derives from `content`; the bar's own
    /// row derives from `chrome`. Call sites must not re-derive `rows - 1`.
    #[inline]
    pub fn layout(&self) -> ScreenLayout {
        self.tab_bar.position.layout(GridSize::new(
            self.screen_cols as usize,
            self.screen_rows as usize,
        ))
    }

    /// Rows/columns pane content may occupy.
    #[inline(always)]
    pub fn workspace_rect(&self) -> Rect {
        self.layout().content
    }

    /// The row(s) owned by the tab bar chrome.
    #[inline(always)]
    pub fn tab_bar_rect(&self) -> Rect {
        self.layout().chrome
    }

    pub fn create_new_tab(&mut self, title: Option<&str>) -> io::Result<u32> {
        let tab_idx = self.tabs.len();
        // Monotonic, NOT `len + 1`: closing a tab must never recycle an id
        // that another tab (or a stale IPC target) still refers to.
        let new_tab_id = self.next_tab_id;
        self.next_tab_id += 1;
        let default_title = format!("#{}", new_tab_id);
        let tab_title = title.unwrap_or(&default_title).to_string();
        let mut tab = Tab::new(new_tab_id, tab_title);

        let workspace = self.workspace_rect();

        if !self.sock_path.is_empty() {
            let pty_pair = crate::pty::open_nonblocking_pty(workspace.width, workspace.height)?;
            let pane_id = self.next_pane_id;
            self.next_pane_id += 1;

            let cwd = self.active_pane_cwd();
            let child_pid = crate::pty::spawn_login_shell(
                pty_pair.slave,
                &self.sock_path,
                pane_id,
                new_tab_id,
                cwd.as_deref(),
            )?;
            let viewport =
                Viewport::new(workspace.x, workspace.y, workspace.width, workspace.height);
            let rect = workspace;
            let mut pane = Pane::new(pane_id, child_pid, pty_pair.master, viewport, 2000)?;
            pane.set_cell_px(self.cell_px);
            self.register_pane_sources(&mut pane)?;

            tab.bsp_arena = BspArena::new(pane_id, rect);
            tab.panes.insert(pane_id, pane);
            tab.active_pane_id = pane_id;
            self.pid_to_pane.insert(child_pid, pane_id);
        }

        self.tabs.push(tab);
        self.switch_to_tab(tab_idx);

        log::debug!("Created new tab id {} (idx {})", new_tab_id, tab_idx);
        Ok(new_tab_id)
    }

    pub fn copy_text_to_clipboard(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.clipboard_buffer = text.to_string();
        crate::clipboard::copy_to_wayland_pipe_fallback(text);
        let osc52 = crate::clipboard::make_osc_52_wayland(text);
        let _ = self
            .host_stdout
            .flush(&crate::sink::FrameBuffer::from_bytes(osc52.as_bytes()));
    }

    pub fn force_redraw_screen(&mut self) {
        for cell in &mut self.compositor.back {
            *cell = TerminalCell::SENTINEL;
        }
        self.invalidate_all_panes();
    }

    pub fn invalidate_all_panes(&mut self) {
        self.compositor.invalidate_sixel();
        for r in 0..self.screen_rows as usize {
            let row = self.compositor.front_row_mut(r);
            for cell in row.iter_mut() {
                *cell = TerminalCell::default();
            }
        }
        if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
            for pane in tab.panes.values_mut() {
                pane.viewport
                    .damage
                    .mark_all(pane.grid.height().max(pane.viewport.height as usize));
            }
        }
        self.compositor.damage.mark_all(self.screen_rows as usize);
        self.tab_bar.mark_dirty();
        self.needs_render = true;
    }

    /// Route one structural tree event to the state that must not outlive the
    /// mutation (docs/65 §6). The match is the contract: every event variant
    /// has to be answered, or the compiler rejects a future pixel source that
    /// forgets one.
    ///
    /// Pixel owners are consumed BEFORE the pane is removed (`Detached`) so
    /// their full-invalidation latch still reaches the compositor; the host's
    /// mirrors are intentionally untouched here because they are diffed
    /// change-only off the active pane at render time (docs/63) — forgetting
    /// them would suppress the "clear on focus" emission.
    fn note_tree_event(&mut self, ev: TreeEvent) {
        match ev {
            TreeEvent::Focused { .. } => {}
            TreeEvent::Detached { pane_id } | TreeEvent::Resized { pane_id } => {
                let stale = match self.pane_mut(pane_id) {
                    Some(pane) => {
                        let host = pane.grid.host_mut();
                        host.note_tree_event(ev);
                        host.take_sixel_cleared()
                    }
                    None => false,
                };
                if stale {
                    self.compositor.invalidate_sixel();
                }
            }
        }
    }

    /// Geometry changed for every pane in `tab_idx` (layout collapse, split,
    /// zoom, screen resize). One pass, no per-pane lookup.
    fn note_tree_resized_tab(&mut self, tab_idx: usize) {
        let mut stale = false;
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            for (&pane_id, pane) in tab.panes.iter_mut() {
                let host = pane.grid.host_mut();
                host.note_tree_event(TreeEvent::Resized { pane_id });
                stale |= host.take_sixel_cleared();
            }
        }
        if stale {
            self.compositor.invalidate_sixel();
        }
    }

    pub fn switch_to_tab(&mut self, idx: usize) {
        if idx < self.tabs.len() {
            let prev_pane = self
                .tabs
                .get(self.active_tab_idx)
                .map(|t| t.active_pane_id)
                .unwrap_or(0);
            self.active_tab_idx = idx;
            let next_pane = self
                .tabs
                .get(self.active_tab_idx)
                .map(|t| t.active_pane_id)
                .unwrap_or(0);
            self.update_pane_focus(prev_pane, next_pane);
            self.invalidate_all_panes();
            self.update_host_window_title();
            log::debug!("Switched to tab idx {} (id {})", idx, self.tabs[idx].id);
        }
    }

    /// Sets the outer terminal emulator window title via OSC 2.
    /// Emits `\x1b]2;smux: <title> (<tty>)\x07`, which Wayland and X11 compositors
    /// (Niri, Sway, Hyprland, River, KWin) display in window switchers (srun).
    pub fn update_host_window_title(&mut self) {
        if self.tty == "unknown" || self.tty.is_empty() {
            return;
        }
        let active_tab = &self.tabs[self.active_tab_idx];
        let title_seq = if active_tab.title.is_empty() {
            format!("\x1b]2;smux ({})\x07", self.tty)
        } else {
            format!("\x1b]2;smux: {} ({})\x07", active_tab.title, self.tty)
        };
        let _ = self
            .host_stdout
            .flush(&crate::sink::FrameBuffer::from_bytes(title_seq.as_bytes()));
    }

    pub fn close_tab(&mut self, idx: usize) -> bool {
        if self.tabs.len() <= 1 || idx >= self.tabs.len() {
            return false;
        }
        // Every pane in the tab leaves the visible tree with it; latch host
        // invalidation before the state is dropped (docs/65 §6).
        let mut stale_pixels = false;
        for (&pane_id, pane) in self.tabs[idx].panes.iter_mut() {
            let host = pane.grid.host_mut();
            host.note_tree_event(TreeEvent::Detached { pane_id });
            stale_pixels |= host.take_sixel_cleared();
        }
        if stale_pixels {
            self.compositor.invalidate_sixel();
        }
        let tab = self.tabs.remove(idx);
        for (_, pane) in tab.panes {
            if let Some(token) = pane.token {
                let _ = self.loop_handle.remove(token);
            }
        }
        let new_idx = if self.active_tab_idx > idx {
            self.active_tab_idx - 1
        } else if self.active_tab_idx >= self.tabs.len() {
            self.tabs.len() - 1
        } else {
            self.active_tab_idx
        };
        self.switch_to_tab(new_idx);
        log::debug!("Closed tab idx {}, new active tab idx {}", idx, new_idx);
        true
    }

    pub fn resize_active_pane(&mut self, dir: ResizeDirection, delta: u16) {
        let resized = match self.tabs.get_mut(self.active_tab_idx) {
            Some(tab) => tab.resize_active_pane(dir, delta),
            None => false,
        };
        if resized {
            self.note_tree_resized_tab(self.active_tab_idx);
            self.invalidate_all_panes();
            self.needs_render = true;
        }
    }

    pub fn handle_resize(&mut self, new_cols: u16, new_rows: u16) {
        if new_cols == 0 || new_rows == 0 {
            return;
        }
        self.screen_cols = new_cols;
        self.screen_rows = new_rows;
        self.compositor = Compositor::new(new_cols as usize, new_rows as usize);

        // Physically clear host screen on resize so that previous frame remains
        // (such as initial startup fallback 120x40 before Wayland geometry configures) do not linger
        let _ = self.host_stdout.write_all(b"\x1b[2J\x1b[H");
        self.physical_cursor = PhysicalCursor::UNKNOWN;

        let new_bounds = self.workspace_rect();

        for tab in &mut self.tabs {
            tab.bsp_arena.compute_layout(new_bounds);
            if let Some(active_id) = tab.zoomed_pane {
                if let Some(pane) = tab.panes.get_mut(&active_id) {
                    pane.apply_rect(new_bounds);
                }
            } else {
                tab.apply_layout_and_notify_children();
            }
        }

        for tab_idx in 0..self.tabs.len() {
            self.note_tree_resized_tab(tab_idx);
        }
        self.invalidate_all_panes();
    }

    pub fn active_pane_size(&self) -> (u16, u16) {
        let active_tab = &self.tabs[self.active_tab_idx];
        if let Some(pane) = active_tab.panes.get(&active_tab.active_pane_id) {
            (pane.viewport.width, pane.viewport.height)
        } else {
            let workspace = self.workspace_rect();
            (workspace.width, workspace.height)
        }
    }

    /// Resolve the current working directory of the active pane.
    /// Prioritizes OSC 7 reported path, falling back to Linux procfs (/proc/<pid>/cwd).
    pub fn active_pane_cwd(&self) -> Option<std::path::PathBuf> {
        let active_tab = self.tabs.get(self.active_tab_idx)?;
        let pane = active_tab.panes.get(&active_tab.active_pane_id)?;

        // Priority 1: OSC 7 reported working directory
        if let Some(cwd) = pane.grid.host().cwd()
            && cwd.is_dir()
        {
            return Some(cwd.clone());
        }

        // Priority 2: Fallback to reading /proc/<child_pid>/cwd via kernel procfs
        if pane.child_pid > 0
            && let Ok(link) = std::fs::read_link(format!("/proc/{}/cwd", pane.child_pid))
            && link.is_dir()
        {
            return Some(link);
        }

        None
    }

    #[inline(always)]
    fn pane(&self, pane_id: u32) -> Option<&Pane> {
        if pane_id == 0 {
            return None;
        }
        let tab_idx = self.locate_pane(pane_id)?;
        self.tabs[tab_idx].panes.get(&pane_id)
    }

    fn pane_mut(&mut self, pane_id: u32) -> Option<&mut Pane> {
        if pane_id == 0 {
            return None;
        }
        let tab_idx = self.locate_pane(pane_id)?;
        self.tabs[tab_idx].panes.get_mut(&pane_id)
    }

    fn register_pane_sources(&self, pane: &mut Pane) -> io::Result<()> {
        let pane_id = pane.id;
        let child_pid = pane.child_pid;
        let raw_fd = pane.pty_master.as_raw_fd();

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

        pane.token = Some(token);

        if child_pid > 0
            && let Some(pid) = Pid::from_raw(child_pid as i32)
            && let Ok(pfd) = rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::NONBLOCK)
        {
            let pidfd_source = Generic::new(pfd, Interest::READ, Mode::Level);
            pane.pidfd_token = self
                .loop_handle
                .insert_source(pidfd_source, move |_readiness, _fd, session| {
                    log::info!(
                        "pidfd signaled exit for child_pid {} in pane_id {}",
                        child_pid,
                        pane_id
                    );
                    session.handle_child_exit(pane_id);
                    Ok(PostAction::Remove)
                })
                .ok();
        }
        Ok(())
    }

    /// Emits FocusOut (\x1b[O) to previous pane and FocusIn (\x1b[I) to newly focused pane
    /// if DEC Mode 1004 (Focus Reporting) was requested by child applications (e.g. Neovim, fish).
    pub fn update_pane_focus(&mut self, prev_pane_id: u32, next_pane_id: u32) {
        if prev_pane_id == next_pane_id {
            return;
        }
        // Canonical focus funnel: pixel owners get the lifecycle event they
        // currently ignore (focus does not move pixels), so a future
        // focus-scoped feature must state its policy there.
        self.note_tree_event(TreeEvent::Focused {
            pane_id: prev_pane_id,
            active: false,
        });
        self.note_tree_event(TreeEvent::Focused {
            pane_id: next_pane_id,
            active: true,
        });
        if let Some(prev) = self.pane(prev_pane_id) {
            prev.notify_focus(false);
        }
        if let Some(next) = self.pane(next_pane_id) {
            next.notify_focus(true);
        }
    }

    pub fn add_pane(
        &mut self,
        child_pid: u32,
        pty_master: OwnedFd,
        viewport: Viewport,
    ) -> io::Result<u32> {
        let pane_id = self.next_pane_id;
        self.next_pane_id += 1;

        let rect = Rect::new(viewport.x, viewport.y, viewport.width, viewport.height);
        let mut pane = Pane::new(pane_id, child_pid, pty_master, viewport, 2000)?;
        pane.set_cell_px(self.cell_px);
        self.register_pane_sources(&mut pane)?;

        let active_tab = &mut self.tabs[self.active_tab_idx];
        if active_tab.bsp_arena.is_empty() {
            active_tab.bsp_arena = BspArena::new(pane_id, rect);
        }
        active_tab.panes.insert(pane_id, pane);
        active_tab.active_pane_id = pane_id;
        self.pid_to_pane.insert(child_pid, pane_id);
        if active_tab.panes.len() > 1 {
            active_tab.apply_layout_and_notify_children();
            self.note_tree_resized_tab(self.active_tab_idx);
        }
        self.invalidate_all_panes();

        Ok(pane_id)
    }

    pub fn close_pane(&mut self, pane_id: u32) -> Option<u32> {
        // Pixel state (sixel/kitty) must latch host invalidation before it is
        // dropped with the pane (docs/65 §6).
        self.note_tree_event(TreeEvent::Detached { pane_id });
        let active_tab = &mut self.tabs[self.active_tab_idx];
        if let Some(pane) = active_tab.panes.remove(&pane_id) {
            if let Some(token) = pane.token {
                let _ = self.loop_handle.remove(token);
            }
            if let Some(token) = pane.pidfd_token {
                let _ = self.loop_handle.remove(token);
            }
        }
        let next_active = active_tab.bsp_arena.remove_pane(pane_id);
        if let Some(next_id) = next_active {
            active_tab.active_pane_id = next_id;
        } else if let Some(&fallback_id) = active_tab.panes.keys().next() {
            active_tab.active_pane_id = fallback_id;
        } else {
            active_tab.active_pane_id = 0;
        }
        active_tab.apply_layout_and_notify_children();
        let new_active_id = active_tab.active_pane_id;
        // The collapse resizes the surviving sibling(s).
        self.note_tree_resized_tab(self.active_tab_idx);
        self.invalidate_all_panes();
        Some(new_active_id)
    }

    pub fn split_active_pane(
        &mut self,
        child_pid: u32,
        axis: SplitAxis,
        pty_master: OwnedFd,
    ) -> io::Result<u32> {
        let active_tab = &mut self.tabs[self.active_tab_idx];
        let target_pane_id = active_tab.active_pane_id;
        let new_pane_id = self.next_pane_id;
        self.next_pane_id += 1;

        let (_r1, r2) = active_tab
            .bsp_arena
            .split_pane(target_pane_id, new_pane_id, axis, 0.5)
            .map_err(io::Error::other)?;

        let viewport = Viewport::new(r2.x, r2.y, r2.width, r2.height);
        let mut new_pane = Pane::new(new_pane_id, child_pid, pty_master, viewport, 2000)?;
        new_pane.set_cell_px(self.cell_px);
        self.register_pane_sources(&mut new_pane)?;

        let active_tab = &mut self.tabs[self.active_tab_idx];
        active_tab.panes.insert(new_pane_id, new_pane);
        active_tab.active_pane_id = new_pane_id;
        self.pid_to_pane.insert(child_pid, new_pane_id);
        active_tab.apply_layout_and_notify_children();
        // Both the split target and the new pane got new cell rects.
        self.note_tree_resized_tab(self.active_tab_idx);

        self.invalidate_all_panes();

        Ok(new_pane_id)
    }

    pub fn toggle_zoom_active_pane(&mut self) {
        let workspace = self.workspace_rect();
        let active_tab = &mut self.tabs[self.active_tab_idx];
        if active_tab.panes.len() <= 1 {
            return;
        }

        if let Some(_zoomed_id) = active_tab.zoomed_pane.take() {
            // Unzoom: restore BSP layout
            active_tab.apply_layout_and_notify_children();
        } else {
            // Zoom active pane into the whole content area
            let active_id = active_tab.active_pane_id;
            active_tab.zoomed_pane = Some(active_id);
            if let Some(pane) = active_tab.panes.get_mut(&active_id) {
                pane.apply_rect(workspace);
            }
        }
        self.note_tree_resized_tab(self.active_tab_idx);
        self.invalidate_all_panes();
    }

    pub fn focus_pane_direction(&mut self, dir_x: i32, dir_y: i32) {
        #[inline]
        fn axis_focus_cost(
            cur_main: (u16, u16),
            cur_cross: (u16, u16),
            cand_main: (u16, u16),
            cand_cross: (u16, u16),
            forward: bool,
        ) -> Option<i64> {
            let cur_center = cur_main.0 as i32 + cur_main.1 as i32 / 2;
            let cand_center = cand_main.0 as i32 + cand_main.1 as i32 / 2;
            let in_dir = if forward {
                cand_main.0 >= cur_main.0 + 1 && cand_center > cur_center
            } else {
                cand_main.0 + cand_main.1 <= cur_main.0 + cur_main.1 && cand_center < cur_center
            };
            if !in_dir {
                return None;
            }
            let edge_dist = if forward {
                cand_main.0.saturating_sub(cur_main.0 + cur_main.1)
            } else {
                cur_main.0.saturating_sub(cand_main.0 + cand_main.1)
            } as i64;

            let cur_end = cur_cross.0 + cur_cross.1;
            let cand_end = cand_cross.0 + cand_cross.1;
            let overlap = cur_end
                .min(cand_end)
                .saturating_sub(cur_cross.0.max(cand_cross.0));
            if overlap > 0 {
                Some(edge_dist * 10 - overlap as i64)
            } else {
                let gap = if cand_cross.0 >= cur_end {
                    cand_cross.0 - cur_end
                } else {
                    cur_cross.0 - cand_end
                } as i64;
                Some(100_000 + edge_dist * 10 + gap * 100)
            }
        }

        let active_tab = &mut self.tabs[self.active_tab_idx];
        if active_tab.panes.len() <= 1 {
            return;
        }
        let cur_id = active_tab.active_pane_id;
        let Some(cur_vp) = active_tab.panes.get(&cur_id).map(|p| &p.viewport) else {
            return;
        };

        let mut best_id = None;
        let mut min_cost = i64::MAX;

        for (&pane_id, pane) in &active_tab.panes {
            if pane_id == cur_id {
                continue;
            }
            let p_vp = &pane.viewport;
            let cost = match (dir_x, dir_y) {
                (-1, 0) | (1, 0) => axis_focus_cost(
                    (cur_vp.x, cur_vp.width),
                    (cur_vp.y, cur_vp.height),
                    (p_vp.x, p_vp.width),
                    (p_vp.y, p_vp.height),
                    dir_x > 0,
                ),
                (0, -1) | (0, 1) => axis_focus_cost(
                    (cur_vp.y, cur_vp.height),
                    (cur_vp.x, cur_vp.width),
                    (p_vp.y, p_vp.height),
                    (p_vp.x, p_vp.width),
                    dir_y > 0,
                ),
                _ => None,
            };
            if let Some(c) = cost
                && c < min_cost
            {
                min_cost = c;
                best_id = Some(pane_id);
            }
        }

        if let Some(id) = best_id {
            let prev_id = active_tab.active_pane_id;
            active_tab.zoomed_pane = None;
            active_tab.active_pane_id = id;
            self.update_pane_focus(prev_id, id);
            self.invalidate_all_panes();
            self.needs_render = true;
        }
    }

    /// Returns the index of the tab that owns `pane_id`, if any.
    fn locate_pane(&self, pane_id: u32) -> Option<usize> {
        self.tabs
            .iter()
            .position(|tab| tab.panes.contains_key(&pane_id))
    }

    /// Returns `true` when every tab has zero panes.
    fn all_tabs_empty(&self) -> bool {
        self.tabs.iter().all(|tab| tab.panes.is_empty())
    }

    /// Close a pane inside a known tab index, updating layout and exit state.
    fn close_pane_in_tab(&mut self, tab_idx: usize, pane_id: u32) {
        // Before the pane is dropped: its pixel owners latch host invalidation.
        self.note_tree_event(TreeEvent::Detached { pane_id });
        let tab = &mut self.tabs[tab_idx];

        // Clean up PID -> pane mapping before the pane is dropped
        if let Some(pid) = tab.panes.get(&pane_id).map(|p| p.child_pid) {
            self.pid_to_pane.remove(&pid);
        }

        // Remove pane and its calloop event source tokens
        if let Some(pane) = tab.panes.remove(&pane_id) {
            if let Some(token) = pane.token {
                let _ = self.loop_handle.remove(token);
            }
            if let Some(token) = pane.pidfd_token {
                let _ = self.loop_handle.remove(token);
            }
        }

        // Pick new active pane: BSP survivor → first remaining → 0
        tab.active_pane_id = tab
            .bsp_arena
            .remove_pane(pane_id)
            .or_else(|| tab.panes.keys().next().copied())
            .unwrap_or(0);
        let next_active = tab.active_pane_id;

        tab.apply_layout_and_notify_children();
        let tab_empty = tab.panes.is_empty();
        // The collapse resizes the surviving sibling(s).
        self.note_tree_resized_tab(tab_idx);

        // Empty tab handling
        if tab_empty {
            if self.tabs.len() > 1 {
                if !self.close_tab(tab_idx) {
                    log::warn!("close_tab({tab_idx}) returned false");
                }
            } else {
                self.should_exit = true;
                log::info!("Last pane exited in last tab, exiting smux");
            }
        } else if tab_idx == self.active_tab_idx {
            self.invalidate_all_panes();
        }

        // Safety net: all tabs empty → exit even if close_tab failed
        if !self.should_exit && self.all_tabs_empty() {
            self.should_exit = true;
            log::info!("All tabs empty, exiting smux");
        }

        self.update_pane_focus(pane_id, next_active);
    }

    pub fn close_pane_and_check_exit(&mut self, pane_id: u32) {
        let Some(tab_idx) = self.locate_pane(pane_id) else {
            log::warn!("close_pane_and_check_exit: pane_id {pane_id} not found");
            return;
        };
        self.close_pane_in_tab(tab_idx, pane_id);
    }

    /// Invoked when a child shell process terminates (via pidfd readable event).
    /// Sends SIGHUP and SIGCONT to the process group to terminate any orphaned background
    /// daemons (e.g. npm, cargo watch, ssh) holding open the slave PTY, reaps the
    /// zombie, and collapses the split immediately.
    pub fn handle_child_exit(&mut self, pane_id: u32) {
        let child_pid = self
            .locate_pane(pane_id)
            .and_then(|t_idx| self.tabs[t_idx].panes.get(&pane_id).map(|p| p.child_pid))
            .or_else(|| self.stashed_panes.get(&pane_id).map(|s| s.pane.child_pid));

        if let Some(pid_raw) = child_pid {
            if let Some(pid) = Pid::from_raw(pid_raw as i32) {
                let _ = kill_process_group(pid, Signal::HUP);
                let _ = kill_process_group(pid, Signal::CONT);
                let _ = waitpid(Some(pid), WaitOptions::NOHANG);
            }
        }

        self.close_pane_and_check_exit(pane_id);
    }

    /// Force-close a pane: SIGKILL its entire process group, then close it.
    /// Children are spawned via `setsid()` + `TIOCSCTTY` (see `pty.rs`), so the
    /// shell is the leader of its own session/process group and `child_pid` is
    /// also the pgid — killing the group takes down hung fish jobs (e.g. a shell
    /// stuck waiting on background jobs after `exit`) along with the shell.
    pub fn force_close_pane(&mut self, pane_id: u32) {
        let Some(tab_idx) = self.locate_pane(pane_id) else {
            log::warn!("force_close_pane: pane_id {pane_id} not found");
            return;
        };
        if let Some(child_pid) = self.tabs[tab_idx].panes.get(&pane_id).map(|p| p.child_pid) {
            // ESRCH just means the group already exited; ignore it.
            if let Some(pid) = Pid::from_raw(child_pid as i32) {
                if let Err(err) = kill_process_group(pid, Signal::KILL) {
                    log::debug!("force_close_pane: killpg({child_pid}) failed: {err}");
                }
            }
        }
        self.close_pane_in_tab(tab_idx, pane_id);
    }

    /// Stash (hide) the active pane into the session-wide background pool.
    /// The pane's process continues running and its PTY continues draining, but its
    /// screen tile is collapsed and its sibling expands to fill the space.
    pub fn stash_active_pane(&mut self) -> Result<u32, String> {
        if self.tabs.is_empty() {
            return Err("No active tab".to_string());
        }

        // Guard: Disallow stashing if this is the only remaining visible pane in the session
        let total_visible_panes: usize = self.tabs.iter().map(|t| t.panes.len()).sum();
        if total_visible_panes <= 1 {
            return Err("Cannot stash the only remaining visible pane in session".to_string());
        }

        let active_tab_idx = self.active_tab_idx;
        let active_tab = &mut self.tabs[active_tab_idx];
        let target_pane_id = active_tab.active_pane_id;

        if target_pane_id == 0 || !active_tab.panes.contains_key(&target_pane_id) {
            return Err("No active pane to stash".to_string());
        }

        // Capture origin split axis before collapsing the node from BSP tree
        let origin_axis = active_tab.bsp_arena.parent_split_axis(target_pane_id);

        // The pane leaves the visible tree: its pixel owners latch host
        // invalidation before the state moves to the stash pool (docs/65 §6).
        self.note_tree_event(TreeEvent::Detached {
            pane_id: target_pane_id,
        });
        let active_tab = &mut self.tabs[active_tab_idx];

        let pane = active_tab.panes.remove(&target_pane_id).unwrap();
        let next_active = active_tab.bsp_arena.remove_pane(target_pane_id);
        if let Some(next_id) = next_active {
            active_tab.active_pane_id = next_id;
        } else if let Some(&fallback_id) = active_tab.panes.keys().next() {
            active_tab.active_pane_id = fallback_id;
        } else {
            active_tab.active_pane_id = 0;
        }
        active_tab.apply_layout_and_notify_children();
        let tab_id = active_tab.id;
        // The sibling expands into the vacated cells.
        self.note_tree_resized_tab(active_tab_idx);
        let stashed = StashedPane {
            pane,
            origin_tab_id: tab_id,
            origin_axis,
            stashed_at: std::time::Instant::now(),
        };
        self.stashed_panes.insert(target_pane_id, stashed);

        // If the tab is now empty and other tabs exist, close the empty tab
        if self.tabs[active_tab_idx].panes.is_empty() && self.tabs.len() > 1 {
            self.close_tab(active_tab_idx);
        }

        self.invalidate_all_panes();
        self.needs_render = true;
        log::info!(
            "Stashed pane #{} into session background pool (origin_axis: {:?})",
            target_pane_id,
            origin_axis
        );
        Ok(target_pane_id)
    }

    /// Restore a previously stashed (hidden) pane back into the active tab or a new tab.
    pub fn restore_stashed_pane(&mut self, pane_id: u32) -> Result<u32, String> {
        let stashed = self
            .stashed_panes
            .remove(&pane_id)
            .ok_or_else(|| format!("Stashed pane #{pane_id} not found"))?;
        let preferred_axis = stashed.origin_axis;
        let mut pane = stashed.pane;

        let workspace = self.workspace_rect();

        if self.tabs.is_empty() {
            let new_tab_id = self.create_new_tab(None).map_err(|e| e.to_string())?;
            let tab = self.tabs.iter_mut().find(|t| t.id == new_tab_id).unwrap();
            pane.apply_rect(workspace);
            tab.bsp_arena = BspArena::new(pane_id, workspace);
            tab.active_pane_id = pane_id;
            tab.panes.insert(pane_id, pane);
            self.invalidate_all_panes();
            return Ok(pane_id);
        }

        let active_tab = &mut self.tabs[self.active_tab_idx];
        if active_tab.panes.is_empty() {
            pane.apply_rect(workspace);
            active_tab.bsp_arena = BspArena::new(pane_id, workspace);
            active_tab.active_pane_id = pane_id;
            active_tab.panes.insert(pane_id, pane);
            self.invalidate_all_panes();
            return Ok(pane_id);
        }

        // Unzoom active tab if zoomed
        active_tab.zoomed_pane = None;

        // Determine split axis: prefer origin axis (e.g. restore Below if originally Horizontal!),
        // otherwise fallback to aspect ratio
        let (active_w, active_h) = self.active_pane_size();
        let axis = preferred_axis.unwrap_or_else(|| {
            if active_w >= active_h.saturating_mul(2) {
                SplitAxis::Vertical
            } else {
                SplitAxis::Horizontal
            }
        });

        let active_tab = &mut self.tabs[self.active_tab_idx];
        match active_tab
            .bsp_arena
            .split_pane(active_tab.active_pane_id, pane_id, axis, 0.5)
        {
            Ok(_) => {
                active_tab.active_pane_id = pane_id;
                active_tab.panes.insert(pane_id, pane);
                active_tab.apply_layout_and_notify_children();
                self.invalidate_all_panes();
                self.needs_render = true;
                log::info!(
                    "Restored stashed pane #{} (axis: {:?}) as split in active tab",
                    pane_id,
                    axis
                );
                Ok(pane_id)
            }
            Err(_) => {
                log::info!(
                    "Pane space too small to split; restoring stashed pane #{} to a new tab",
                    pane_id
                );
                let new_tab_id = self.create_new_tab(None).map_err(|e| e.to_string())?;
                let tab = self.tabs.iter_mut().find(|t| t.id == new_tab_id).unwrap();
                pane.apply_rect(workspace);
                tab.bsp_arena = BspArena::new(pane_id, workspace);
                tab.active_pane_id = pane_id;
                tab.panes.insert(pane_id, pane);
                self.invalidate_all_panes();
                Ok(pane_id)
            }
        }
    }

    /// Toggle the active split axis between Horizontal and Vertical.
    pub fn toggle_active_split_axis(&mut self) -> Result<SplitAxis, String> {
        let active_tab = &mut self.tabs[self.active_tab_idx];
        let target_pane_id = active_tab.active_pane_id;
        if target_pane_id == 0 {
            return Err("No active pane".to_string());
        }

        let new_axis = active_tab
            .bsp_arena
            .toggle_split_axis(target_pane_id)
            .map_err(|e| e.to_string())?;

        active_tab.apply_layout_and_notify_children();
        self.note_tree_resized_tab(self.active_tab_idx);
        self.invalidate_all_panes();
        self.compositor.damage.mark_all(self.screen_rows as usize);
        self.tab_bar.mark_dirty();
        self.needs_render = true;
        log::info!(
            "Toggled split axis of pane #{} to {:?}",
            target_pane_id,
            new_axis
        );
        Ok(new_axis)
    }

    /// Swap the active pane with its immediate sibling in the split tree.
    pub fn swap_active_pane(&mut self) -> Result<(), String> {
        let active_tab = &mut self.tabs[self.active_tab_idx];
        let target_pane_id = active_tab.active_pane_id;
        if target_pane_id == 0 {
            return Err("No active pane".to_string());
        }

        active_tab
            .bsp_arena
            .swap_sibling_panes(target_pane_id)
            .map_err(|e| e.to_string())?;

        active_tab.apply_layout_and_notify_children();
        self.note_tree_resized_tab(self.active_tab_idx);
        self.invalidate_all_panes();
        self.compositor.damage.mark_all(self.screen_rows as usize);
        self.tab_bar.mark_dirty();
        self.needs_render = true;
        log::info!("Swapped sibling panes for active pane #{}", target_pane_id);
        Ok(())
    }

    pub fn handle_pty_read(&mut self, pane_id: u32) {
        const MAX_PTY_READS_PER_TICK: usize = 8;
        let mut closed = false;
        let mut found_in_tab = false;

        for tab in self.tabs.iter_mut() {
            if let Some(pane) = tab.panes.get_mut(&pane_id) {
                found_in_tab = true;
                let (any_read, pane_closed, yielded) = drain_pty_into_pane(
                    pane,
                    &mut self.pty_read_buf,
                    &mut self.bytes_ingested,
                    &mut self.governor,
                    MAX_PTY_READS_PER_TICK,
                );
                closed = pane_closed;
                if yielded {
                    self.pty_yielded = true;
                }
                // Attention egress rides render frames, so ANY pane read must
                // wake the render — background-tab notifications/bells would
                // otherwise sit queued until a tab switch (docs/62 §7).
                // Cost is bounded: unchanged rows SIMD-skip, the kinetic
                // governor caps render rate, no-op frames emit nothing.
                if any_read {
                    self.needs_render = true;
                }
                break;
            }
        }

        // If not found in active tabs, check if it's a stashed background pane!
        if !found_in_tab {
            if let Some(stashed) = self.stashed_panes.get_mut(&pane_id) {
                let (any_read, pane_closed, yielded) = drain_pty_into_pane(
                    &mut stashed.pane,
                    &mut self.pty_read_buf,
                    &mut self.bytes_ingested,
                    &mut self.governor,
                    MAX_PTY_READS_PER_TICK,
                );
                closed = pane_closed;
                if yielded {
                    self.pty_yielded = true;
                }
                // Stashed panes are the prime background-notifier (docs/54):
                // their reads must wake the attention drain too (docs/62 §7).
                if any_read {
                    self.needs_render = true;
                }
                if closed {
                    log::debug!("PTY closed for stashed pane_id {}", pane_id);
                    if let Some(removed) = self.stashed_panes.remove(&pane_id) {
                        if let Some(token) = removed.pane.token {
                            let _ = self.loop_handle.remove(token);
                        }
                        if let Some(token) = removed.pane.pidfd_token {
                            let _ = self.loop_handle.remove(token);
                        }
                        self.pid_to_pane.remove(&removed.pane.child_pid);
                    }
                    if self.choose_tree.is_some() {
                        self.open_choose_tree();
                    }
                    return;
                }
            }
        }

        if closed {
            log::debug!("PTY closed for pane_id {}", pane_id);
            self.close_pane_and_check_exit(pane_id);
        }

        // The child just produced output: it is likely also reading its input —
        // a free opportunity to drain pending paste output (no-op when idle).
        self.flush_pending_outputs();
    }

    pub fn open_choose_tree(&mut self) {
        let mut entries = Vec::new();
        let mut selected_idx = 0;
        let active_tab_idx = self.active_tab_idx;

        for (tab_idx, tab) in self.tabs.iter().enumerate() {
            let is_active_tab = tab_idx == active_tab_idx;
            let pane_count = tab.panes.len();
            let pane_str = if pane_count == 1 {
                "1 pane".to_string()
            } else {
                format!("{pane_count} panes")
            };
            let tab_title = if tab.title.is_empty() {
                format!("#{}", tab.id)
            } else {
                tab.title.clone()
            };

            let tab_entry_idx = entries.len();
            if is_active_tab && tab.panes.is_empty() {
                selected_idx = tab_entry_idx;
            }

            entries.push(ChooseTreeEntry {
                target: ChooseTreeTarget::Tab { tab_idx },
                title: format!("{}: \"{}\"", tab_idx, tab_title),
                detail: format!("[{}]", pane_str),
                is_active: is_active_tab,
                is_stashed: false,
                depth: 0,
            });

            let mut pane_ids: Vec<u32> = tab.panes.keys().copied().collect();
            pane_ids.sort();

            for (p_idx, &p_id) in pane_ids.iter().enumerate() {
                let pane = &tab.panes[&p_id];
                let is_active_pane = is_active_tab && p_id == tab.active_pane_id;
                if is_active_pane {
                    selected_idx = entries.len();
                }

                let proc_name = get_pane_process_name(&pane.pty_master)
                    .or_else(|| {
                        pane.program_status
                            .root
                            .as_ref()
                            .and_then(|r| r.app.clone().or_else(|| r.title.clone()))
                    })
                    .unwrap_or_else(|| "shell".to_string());

                let is_last = p_idx + 1 == pane_ids.len();
                let tree_char = if is_last { "└─" } else { "├─" };

                entries.push(ChooseTreeEntry {
                    target: ChooseTreeTarget::Pane {
                        tab_idx,
                        pane_id: p_id,
                    },
                    title: format!("  {} Pane #{}: \"{}\"", tree_char, p_id, proc_name),
                    detail: format!("[{}x{}]", pane.viewport.width, pane.viewport.height),
                    is_active: is_active_pane,
                    is_stashed: false,
                    depth: 1,
                });
            }
        }

        // Append stashed background panes if any are parked in session
        if !self.stashed_panes.is_empty() {
            let mut stashed_ids: Vec<u32> = self.stashed_panes.keys().copied().collect();
            stashed_ids.sort();

            for (s_idx, &s_id) in stashed_ids.iter().enumerate() {
                let stashed = &self.stashed_panes[&s_id];
                let proc_name = get_pane_process_name(&stashed.pane.pty_master)
                    .or_else(|| {
                        stashed
                            .pane
                            .program_status
                            .root
                            .as_ref()
                            .and_then(|r| r.app.clone().or_else(|| r.title.clone()))
                    })
                    .unwrap_or_else(|| "background".to_string());

                let elapsed_secs = stashed.stashed_at.elapsed().as_secs();
                let time_str = if elapsed_secs < 60 {
                    format!("{}s ago", elapsed_secs)
                } else {
                    format!("{}m ago", elapsed_secs / 60)
                };

                let is_last = s_idx + 1 == stashed_ids.len();
                let tree_char = if is_last { "└─" } else { "├─" };

                entries.push(ChooseTreeEntry {
                    target: ChooseTreeTarget::StashedPane { pane_id: s_id },
                    title: format!(
                        "  {} [Stashed] Pane #{}: \"{}\"",
                        tree_char, s_id, proc_name
                    ),
                    detail: format!("[stashed {}]", time_str),
                    is_active: false,
                    is_stashed: true,
                    depth: 1,
                });
            }
        }

        self.choose_tree = Some(ChooseTreeState::new(entries, selected_idx));
        self.compositor.damage.mark_all(self.screen_rows as usize);
        self.tab_bar.mark_dirty();
        self.needs_render = true;
    }

    pub fn close_choose_tree(&mut self) {
        if self.choose_tree.is_some() {
            self.choose_tree = None;
            self.invalidate_all_panes();
        }
    }

    pub fn apply_choose_tree_target(&mut self, target: ChooseTreeTarget) {
        match target {
            ChooseTreeTarget::Tab { tab_idx } => {
                if tab_idx < self.tabs.len() {
                    self.active_tab_idx = tab_idx;
                }
            }
            ChooseTreeTarget::Pane { tab_idx, pane_id } => {
                if tab_idx < self.tabs.len() {
                    let prev_id = self
                        .tabs
                        .get(self.active_tab_idx)
                        .map(|t| t.active_pane_id)
                        .unwrap_or(0);
                    self.active_tab_idx = tab_idx;
                    let tab = &mut self.tabs[self.active_tab_idx];
                    if tab.panes.contains_key(&pane_id) {
                        tab.active_pane_id = pane_id;
                    }
                    self.update_pane_focus(prev_id, pane_id);
                }
            }
            ChooseTreeTarget::StashedPane { pane_id } => {
                let _ = self.restore_stashed_pane(pane_id);
            }
        }
        self.choose_tree = None;
        self.invalidate_all_panes();
    }

    pub fn handle_mouse_event(&mut self, event: &MouseEvent) {
        let col = event.col; // 1-based from SGR
        let row = event.row; // 1-based from SGR

        // 0. Choose-Tree hit-testing
        if let Some(ref mut tree) = self.choose_tree {
            match event.kind {
                MouseEventKind::Press(MouseButton::Left) => {
                    if let Some(target) = tree.handle_mouse_click(col, row) {
                        self.apply_choose_tree_target(target);
                    } else if !tree.is_inside_box(col, row) {
                        self.close_choose_tree();
                    }
                }
                MouseEventKind::Press(MouseButton::WheelUp) => {
                    tree.move_up();
                    self.needs_render = true;
                }
                MouseEventKind::Press(MouseButton::WheelDown) => {
                    tree.move_down();
                    self.needs_render = true;
                }
                _ => {}
            }
            return;
        }

        // 1. Tab Bar hit-testing
        let tab_row_1based = self.tab_bar.row(self.screen_rows) + 1;
        let is_drag_or_release = matches!(
            event.kind,
            MouseEventKind::Drag(_) | MouseEventKind::Release(_)
        );
        if row == tab_row_1based && !is_drag_or_release {
            match event.kind {
                MouseEventKind::Press(MouseButton::Left) => {
                    let col_0 = col.saturating_sub(1);
                    if let Some(action) = self.tab_bar.handle_click(col_0) {
                        match action {
                            TabBarAction::SelectTab(idx) => {
                                self.switch_to_tab(idx);
                            }
                            TabBarAction::CloseTab(idx) => {
                                self.close_tab(idx);
                            }
                            TabBarAction::NewTab => {
                                let _ = self.create_new_tab(None);
                            }
                        }
                    }
                }
                MouseEventKind::Press(MouseButton::WheelUp) => {
                    if self.active_tab_idx > 0 {
                        self.switch_to_tab(self.active_tab_idx - 1);
                    }
                }
                MouseEventKind::Press(MouseButton::WheelDown) => {
                    if self.active_tab_idx + 1 < self.tabs.len() {
                        self.switch_to_tab(self.active_tab_idx + 1);
                    }
                }
                _ => {}
            }
            return;
        }

        // 1.5. Split divider drag handling
        if let Some(drag) = self.split_drag {
            match event.kind {
                MouseEventKind::Drag(MouseButton::Left) => {
                    let col_0 = col.saturating_sub(1);
                    let row_0 = row.saturating_sub(1);
                    match drag.axis {
                        SplitAxis::Vertical => {
                            let available = drag.bounds.width.saturating_sub(1);
                            if available >= 8 {
                                let target_w = col_0.saturating_sub(drag.bounds.x);
                                let min_w = 4.0;
                                let max_w = (available as f32) - 4.0;
                                let clamped_w = (target_w as f32).clamp(min_w, max_w);
                                let new_ratio = clamped_w / (available as f32);
                                let active_tab = &mut self.tabs[self.active_tab_idx];
                                active_tab
                                    .bsp_arena
                                    .set_split_ratio(drag.split_node_id, new_ratio);
                                active_tab.apply_layout_and_notify_children();
                                self.note_tree_resized_tab(self.active_tab_idx);
                                self.invalidate_all_panes();
                                self.needs_render = true;
                            }
                        }
                        SplitAxis::Horizontal => {
                            let available = drag.bounds.height.saturating_sub(1);
                            if available >= 4 {
                                let target_h = row_0.saturating_sub(drag.bounds.y);
                                let min_h = 2.0;
                                let max_h = (available as f32) - 2.0;
                                let clamped_h = (target_h as f32).clamp(min_h, max_h);
                                let new_ratio = clamped_h / (available as f32);
                                let active_tab = &mut self.tabs[self.active_tab_idx];
                                active_tab
                                    .bsp_arena
                                    .set_split_ratio(drag.split_node_id, new_ratio);
                                active_tab.apply_layout_and_notify_children();
                                self.note_tree_resized_tab(self.active_tab_idx);
                                self.invalidate_all_panes();
                                self.needs_render = true;
                            }
                        }
                    }
                    return;
                }
                MouseEventKind::Release(MouseButton::Left) => {
                    self.split_drag = None;
                    self.needs_render = true;
                    return;
                }
                _ => {}
            }
        }

        // Check if mouse press lands on a split divider
        if let MouseEventKind::Press(MouseButton::Left) = event.kind {
            let active_tab = &self.tabs[self.active_tab_idx];
            if active_tab.panes.len() > 1 && active_tab.zoomed_pane.is_none() {
                let col_0 = col.saturating_sub(1);
                let row_0 = row.saturating_sub(1);
                if let Some((node_id, axis)) = active_tab.bsp_arena.find_divider_at(col_0, row_0) {
                    let bounds = active_tab.bsp_arena.nodes[node_id].rect();
                    self.split_drag = Some(SplitDragState {
                        split_node_id: node_id,
                        axis,
                        bounds,
                    });
                    return;
                }
            }
        }

        // 2. Pane hit-testing
        let active_tab = &mut self.tabs[self.active_tab_idx];
        let mut hit_pane_id = None;

        for (&id, pane) in &active_tab.panes {
            if col > pane.viewport.x
                && col <= pane.viewport.x + pane.viewport.width
                && row > pane.viewport.y
                && row <= pane.viewport.y + pane.viewport.height
            {
                hit_pane_id = Some(id);
                break;
            }
        }

        let pane_id = match hit_pane_id {
            Some(id) => id,
            None => {
                if is_drag_or_release {
                    active_tab.active_pane_id
                } else {
                    return;
                }
            }
        };

        if let MouseEventKind::Press(MouseButton::Left) = event.kind
            && active_tab.active_pane_id != pane_id
        {
            let prev_id = active_tab.active_pane_id;
            active_tab.active_pane_id = pane_id;
            if let Some(prev) = active_tab.panes.get(&prev_id) {
                prev.notify_focus(false);
            }
            if let Some(next) = active_tab.panes.get(&pane_id) {
                next.notify_focus(true);
            }
            self.needs_render = true;
        }

        let pane = match active_tab.panes.get_mut(&pane_id) {
            Some(p) => p,
            None => return,
        };

        // 3. Child application virtualization vs Buffer scrolling
        let pane_rect = pane.content_rect();

        if pane.grid.modes().mouse_reporting() {
            if let Some(sgr_seq) = virtualize_mouse_for_pane(event, pane_rect) {
                let _ = rustix::io::write(&pane.pty_master, sgr_seq.as_bytes());
            }
            return;
        }

        // Child app without mouse: Buffer scrolling support
        match event.kind {
            MouseEventKind::Press(MouseButton::WheelUp) => {
                if pane.grid.is_alternate_screen() {
                    let _ = rustix::io::write(&pane.pty_master, b"\x1bOA\x1bOA\x1bOA");
                } else {
                    pane.scroll_up(5);
                    self.needs_render = true;
                }
            }
            MouseEventKind::Press(MouseButton::WheelDown) => {
                if pane.grid.is_alternate_screen() {
                    let _ = rustix::io::write(&pane.pty_master, b"\x1bOB\x1bOB\x1bOB");
                } else {
                    pane.scroll_down(5);
                    self.needs_render = true;
                }
            }
            MouseEventKind::Press(MouseButton::Left) => {
                let local = pane_rect.screen_1based_to_local(col, row);
                let abs_line = pane.viewport_row_to_abs_line(local.row);
                // Clicks landing on a wide pair's continuation half anchor on
                // the primary (docs/60).
                let local_col =
                    crate::cell::pair_start_at(pane.get_abs_line_cells(abs_line), local.col);
                let cm = pane
                    .copy_mode
                    .get_or_insert_with(|| CopyModeState::new(local.col, local.row));
                cm.cursor_col = local_col;
                cm.cursor_row = local.row;
                cm.selection_anchor = Some((local_col, abs_line));
                pane.viewport.damage.mark_all(pane.viewport.height as usize);
                self.needs_render = true;
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                // Auto-scroll when dragging past top or bottom of pane
                if row <= pane_rect.y + 1 {
                    pane.scroll_up(1);
                } else if row >= pane_rect.bottom() && pane.viewport.scroll_offset > 0 {
                    pane.scroll_down(1);
                }

                let local = pane_rect.screen_1based_to_local(col, row);
                let abs_line = pane.viewport_row_to_abs_line(local.row);
                let cm = pane
                    .copy_mode
                    .get_or_insert_with(|| CopyModeState::new(local.col, local.row));
                cm.cursor_col = local.col;
                cm.cursor_row = local.row;
                if cm.selection_anchor.is_none() {
                    cm.selection_anchor = Some((local.col, abs_line));
                }
                pane.viewport.damage.mark_all(pane.viewport.height as usize);
                self.needs_render = true;
            }
            MouseEventKind::Release(MouseButton::Left) => {
                let is_live = pane.viewport.scroll_offset == 0;
                let cur_row = pane.copy_mode.as_ref().map_or(0, |cm| cm.cursor_row);
                let cur_abs_line = pane.viewport_row_to_abs_line(cur_row);
                let selection = pane.copy_mode.as_ref().and_then(|cm| {
                    cm.selection_anchor
                        .map(|anchor| (anchor, (cm.cursor_col, cur_abs_line)))
                });
                let mut copied_text = None;
                if let Some((anchor, target)) = selection {
                    if anchor != target {
                        let text = pane.extract_selected_text(anchor, target);
                        if !text.is_empty() {
                            copied_text = Some(text);
                        }
                    } else if !is_live {
                        if let Some(cm) = &mut pane.copy_mode {
                            cm.selection_anchor = None;
                            pane.viewport.damage.mark_all(pane.viewport.height as usize);
                            self.needs_render = true;
                        }
                    }
                }
                if is_live {
                    pane.copy_mode = None;
                    pane.viewport.damage.mark_all(pane.viewport.height as usize);
                    self.needs_render = true;
                }
                if let Some(text) = copied_text {
                    self.copy_text_to_clipboard(&text);
                }
            }
            _ => {}
        }
    }

    pub fn render_frame(&mut self) -> io::Result<()> {
        if !self.needs_render {
            return Ok(());
        }

        let active_tab = &self.tabs[self.active_tab_idx];

        // 1. Render Tab Bar — the bar owns its redraw economics now
        // (docs/65): dirty, overlay, and attention latches live in TabBar.
        let search_prompt = active_tab
            .panes
            .get(&active_tab.active_pane_id)
            .and_then(|p| p.copy_mode.as_ref())
            .and_then(|cm| cm.search_input.clone().map(|s| format!("/{}", s)));

        let attention = attention::tab_attention(&self.tabs, self.active_tab_idx);
        self.tab_bar.note_attention(&attention);

        let tabs_meta: Vec<(u32, &str, Option<char>)> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                (
                    t.id,
                    t.title.as_str(),
                    attention.get(i).copied().flatten().map(Attention::glyph),
                )
            })
            .collect();
        self.tab_bar.draw_if_needed(
            &tabs_meta,
            self.active_tab_idx,
            self.screen_cols,
            search_prompt.as_deref(),
            self.tab_renaming.as_deref(),
            &mut self.compositor,
            &self.theme,
        );

        // 2. Composition for active panes. Pane content is clipped to the
        // content area, NEVER the full screen: a stale/oversized pane rect
        // must not be able to paint the chrome row (the stray-glyph class).
        let screen_rect = self.workspace_rect();
        let active_tab = &mut self.tabs[self.active_tab_idx];
        let is_single_pane = active_tab.panes.len() == 1 || active_tab.zoomed_pane.is_some();
        let zoomed_id = active_tab.zoomed_pane;
        let active_pane_id = active_tab.active_pane_id;

        #[inline(always)]
        fn blit_pane_row(
            compositor: &mut Compositor,
            clipped: Rect,
            row_offset: usize,
            src_cells: &[TerminalCell],
        ) {
            let screen_r = clipped.y as usize + row_offset;
            if screen_r >= clipped.bottom() as usize {
                return;
            }
            let x0 = clipped.x as usize;
            let avail = clipped.width as usize;
            let n = src_cells.len().min(avail);
            let front_row = compositor.front_row_mut(screen_r);
            front_row[x0..x0 + n].copy_from_slice(&src_cells[..n]);
            // Wide-Pair Invariant at pane edges (docs/60 Phase E): a primary
            // clipped by the pane's last column would bleed its glyph into the
            // divider/border on the host; blank it (same rule as resize_matrix).
            if n > 0 && front_row[x0 + n - 1].width == 2 {
                front_row[x0 + n - 1] = TerminalCell::default();
            }
            if n < avail {
                front_row[x0 + n..x0 + avail].fill(TerminalCell::default());
            }
            compositor.damage.mark_row(screen_r);
        }

        for (&pane_id, pane) in &mut active_tab.panes {
            if zoomed_id.is_some_and(|z| z != pane_id) {
                continue;
            }
            let pane_rect = pane.content_rect();
            let clipped = pane_rect.clip(screen_rect);
            if clipped.width == 0 || clipped.height == 0 {
                pane.viewport.damage.clear();
                continue;
            }
            let inner_h = clipped.height as usize;

            if pane.viewport.scroll_offset == 0 {
                // Live Screen from PaneGrid - INCREMENTAL DAMAGE BLIT.
                // Sixel overlay enforcement (docs/63): the host carries pixels
                // our grid never modeled, so a grid-damage row crossing the
                // overlay must re-emit even where cells look unchanged. Rows
                // only force when actually damaged — the frame that installs
                // an image does not wipe it, a later "clear with spaces" does.
                let max_rows = inner_h.min(pane.grid.height());
                let overlay = pane.grid.host().sixel_overlay();
                let touched = pane.grid.host_mut().take_sixel_touched_rows();
                for r in pane.viewport.damage.iter_rows() {
                    if r < max_rows {
                        blit_pane_row(&mut self.compositor, clipped, r, pane.grid.row_cells(r));
                    }
                }
                if let Some(ov) = overlay {
                    for r in touched.iter_rows() {
                        if r < max_rows && r >= ov.y as usize && (r as u16) < ov.bottom() {
                            let strip =
                                Rect::new(clipped.x + ov.x, clipped.y + r as u16, ov.width, 1)
                                    .clip(clipped);
                            self.compositor.force_reemit(strip);
                        }
                    }
                }
                // Graphics ledger forcing (docs/65, vte/graphics.rs): the same
                // damage-driven contract as sixel, once per live placement.
                // Zero-cost when the pane never used APC graphics.
                if !pane.grid.host().graphics_is_empty() {
                    let gtouched = pane.grid.host_mut().take_graphics_touched_rows();
                    let rects = pane.grid.host().graphics_rects();
                    for r in gtouched.iter_rows() {
                        if r < max_rows {
                            for ov in rects.iter() {
                                if r >= ov.y as usize && (r as u16) < ov.bottom() {
                                    let strip = Rect::new(
                                        clipped.x + ov.x,
                                        clipped.y + r as u16,
                                        ov.width,
                                        1,
                                    )
                                    .clip(clipped);
                                    self.compositor.force_reemit(strip);
                                }
                            }
                        }
                    }
                }
            } else {
                let total_lines = pane.buffer.head() + pane.grid.height();
                let start_line = total_lines.saturating_sub(inner_h + pane.viewport.scroll_offset);
                for r in 0..inner_h {
                    let line_cells = pane.get_abs_line_cells(start_line + r);
                    blit_pane_row(&mut self.compositor, clipped, r, line_cells);
                }
                // Overlay forcing is skipped while scrollback is viewed: the
                // pane-local rect no longer maps to screen rows. Scrolling
                // live content drops the overlay via finish_scroll_damage.
            }
            pane.viewport.damage.clear();

            // Apply visual selection highlight if copy mode has an active selection
            let Some(ref cm) = pane.copy_mode else {
                continue;
            };
            let Some(anchor) = cm.selection_anchor else {
                continue;
            };
            let target = (cm.cursor_col, pane.viewport_row_to_abs_line(cm.cursor_row));
            let (p1, p2) = if anchor.1 < target.1 || (anchor.1 == target.1 && anchor.0 <= target.0)
            {
                (anchor, target)
            } else {
                (target, anchor)
            };
            let x0 = clipped.x as usize;
            let w = clipped.width as usize;
            for r in 0..inner_h {
                let r_abs_line = pane.viewport_row_to_abs_line(r);
                if r_abs_line < p1.1 || r_abs_line > p2.1 {
                    continue;
                }
                let c_start = if r_abs_line == p1.1 { p1.0 } else { 0 };
                let c_end = if r_abs_line == p2.1 {
                    (p2.0 + 1).min(w)
                } else {
                    w
                };
                // Highlight bounds follow whole pairs so visual selection
                // matches the yanked text exactly.
                let (c_start, c_end) = {
                    let cells = pane.get_abs_line_cells(r_abs_line);
                    let (s, e) = crate::cell::pair_closed_cols(cells, c_start, c_end);
                    (s.min(w), e.min(w))
                };
                if c_start >= c_end || c_start >= w {
                    continue;
                }
                let screen_r = clipped.y as usize + r;
                let front_row = self.compositor.front_row_mut(screen_r);
                for cell in &mut front_row[x0 + c_start..x0 + c_end] {
                    cell.attr |= crate::pen::attr::REVERSE;
                    cell.bg_color = self.theme.selection_bg;
                    cell.fg_color = self.theme.selection_fg;
                }
                self.compositor.damage.mark_row(screen_r);
            }
        }

        if !is_single_pane {
            self.compositor
                .draw_split_dividers(&active_tab.bsp_arena, active_pane_id, &self.theme);
        }

        // Render Choose-Tree interactive window/pane selector overlay
        if let Some(ref mut tree) = self.choose_tree {
            tree.draw(&mut self.compositor, &self.theme);
        }

        // If a pane that previously emitted Sixel cleared/exited its screen, invalidate
        // the Sixel backing buffer so blank cells erase leftover outer-terminal pixels.
        let mut any_sixel_cleared = false;
        for pane in self.tabs[self.active_tab_idx].panes.values_mut() {
            if pane.grid.host_mut().take_sixel_cleared() {
                any_sixel_cleared = true;
            }
        }
        if any_sixel_cleared {
            self.compositor.invalidate_sixel();
        }

        // 3. Differential scan and escape sequence emission
        let active_tab = &self.tabs[self.active_tab_idx];
        let has_extras = active_tab.panes.values().any(|p| p.grid.has_extras());

        let mut screen_ul: HashMap<(usize, usize), u32> = HashMap::new();
        let mut screen_links: HashMap<(usize, usize), &str> = HashMap::new();
        let active_graphemes: &[String] = active_tab
            .panes
            .get(&active_tab.active_pane_id)
            .map_or(&[], |p| p.grid.grapheme_pool());

        if has_extras {
            for (&pane_id, pane) in &active_tab.panes {
                if zoomed_id.is_some_and(|z| z != pane_id) || pane.viewport.scroll_offset != 0 {
                    continue;
                }
                let rect = pane.content_rect();
                pane.grid
                    .collect_visible_extras(rect, &mut screen_ul, &mut screen_links);
            }
        }

        let extras_ref = if has_extras {
            Some(RenderExtras {
                ul_colors: &screen_ul,
                links: &screen_links,
                graphemes: active_graphemes,
            })
        } else {
            None
        };

        let mut scope = FrameScope::begin(
            &mut self.frame_buffer,
            &mut self.physical_cursor,
            &mut self.pen,
        );

        diff_and_render_rows_with_extras(
            &self.compositor.front,
            &mut self.compositor.back,
            &self.compositor.damage,
            self.screen_cols as usize,
            &mut scope,
            extras_ref.as_ref(),
        );

        let (cursor_pos, cursor_style) = if self.choose_tree.is_some() {
            (
                Pos::ZERO,
                CursorStyle {
                    shape: CursorShape::Default,
                    deccsusr_blink: false,
                    mode12_blink: false,
                    visible: false,
                },
            )
        } else {
            let active_tab = &self.tabs[self.active_tab_idx];
            if let Some(pane) = active_tab.panes.get(&active_tab.active_pane_id) {
                let rect = pane.content_rect();
                if pane.viewport.scroll_offset > 0 {
                    let pos = pane
                        .copy_mode
                        .as_ref()
                        .map_or(crate::bsp::GridPos::ZERO, |c| {
                            crate::bsp::GridPos::new(c.cursor_col, c.cursor_row)
                        });
                    (
                        rect.clamp_local(pos, screen_rect),
                        CursorStyle {
                            shape: CursorShape::Block,
                            deccsusr_blink: false,
                            mode12_blink: false,
                            visible: true,
                        },
                    )
                } else {
                    (
                        rect.clamp_local(pane.grid.cursor_pos(), screen_rect),
                        pane.grid.cursor_style(),
                    )
                }
            } else {
                (Pos::ZERO, CursorStyle::DEFAULT)
            }
        };

        let mut pending_host_events = Vec::new();
        let mut emitted_sixel = false;
        {
            let active_tab = &mut self.tabs[self.active_tab_idx];
            let active_id = active_tab.active_pane_id;
            let zoomed_id = active_tab.zoomed_pane;
            for (&pane_id, pane) in &mut active_tab.panes {
                if zoomed_id.is_some_and(|z| z != pane_id) {
                    continue;
                }
                let pane_rect = pane.content_rect();
                let live_view = pane.viewport.scroll_offset == 0;
                if pane_id == active_id {
                    for event in pane.grid.host_mut().drain_events() {
                        match event {
                            HostEvent::Sixel { pos, data } if live_view => {
                                let sixel_pos = pane_rect.clamp_local(pos, screen_rect);
                                scope.write_sixel(sixel_pos, &data);
                                emitted_sixel = true;
                            }
                            HostEvent::Sixel { .. } => {}
                            other => pending_host_events.push(other),
                        }
                    }
                } else if live_view {
                    for (pos, data) in pane.grid.host_mut().drain_sixel_events() {
                        let sixel_pos = pane_rect.clamp_local(pos, screen_rect);
                        scope.write_sixel(sixel_pos, &data);
                        emitted_sixel = true;
                    }
                }
            }
        }
        if emitted_sixel {
            self.compositor.mark_sixel_active();
        }

        scope.finish(cursor_pos, cursor_style);

        // ── Attention drain (docs/62 §2.1) ────────────────────────────────────
        // Notifications: re-emitted from ANY pane, enriched with the pane
        // attribution the host cannot know. Presentational events (APC/pointer):
        // visible pane only — stale events from hidden panes are dropped, which
        // also ends the unbounded-queue behavior. Bells: visible pane forwards
        // raw BEL (foot's own urgent/beep policy applies); a pane that just
        // became visible consumes its latch silently (arrival == acknowledgment);
        // hidden panes keep latches as the badge source.
        let active_visible = (
            self.active_tab_idx,
            self.tabs[self.active_tab_idx].active_pane_id,
        );
        // On the very first rendered frame there is no previous focus: the
        // pane has been watched since spawn, so its bells forward normally.
        let was_same_active = match self.prev_active_key {
            None => true,
            Some(key) => key == active_visible,
        };

        let active_label = self.tabs[self.active_tab_idx]
            .panes
            .get(&active_visible.1)
            .map(|pane| attention::attention_label(self.tabs[self.active_tab_idx].id, pane));

        // Host-mirror diff for out-of-grid pane metadata (docs/63 pattern):
        // emit only on change, clear when the newly active pane never set it.
        let (desired_osc9, desired_pointer) = {
            let pane = self.tabs[self.active_tab_idx]
                .panes
                .get(&active_visible.1);
            (
                pane.and_then(|p| p.grid.host().osc9_progress()),
                pane.and_then(|p| p.grid.host().pointer_shape()),
            )
        };
        if desired_osc9 != self.host_osc9 {
            match desired_osc9 {
                Some((state, percent)) => self.frame_buffer.write_osc9_progress(state, percent),
                None => self.frame_buffer.write_osc9_progress_off(),
            }
            self.host_osc9 = desired_osc9;
        }
        if desired_pointer != self.host_pointer.as_deref() {
            match desired_pointer {
                Some(shape) => {
                    self.frame_buffer.write_str("\x1b]22;");
                    self.frame_buffer.write_str(shape);
                    self.frame_buffer.write_str("\x1b\\");
                }
                None => self.frame_buffer.write_str("\x1b]22;default\x1b\\"),
            }
            self.host_pointer = desired_pointer.map(Box::<str>::from);
        }

        for event in pending_host_events {
            match event {
                HostEvent::Notification { title, msg } => {
                    if let Some(label) = active_label.as_deref() {
                        let seq = attention::attention_seq(label, &title, &msg);
                        self.frame_buffer.write_str(&seq);
                    }
                }
                HostEvent::ApcForward(apc) => {
                    self.frame_buffer.extend_from_slice(b"\x1b_");
                    self.frame_buffer.extend_from_slice(&apc);
                    self.frame_buffer.extend_from_slice(b"\x1b\\");
                }
                HostEvent::PointerShape(_) => {
                    // Pane-local shape was stored by the OSC handler; the
                    // host-mirror diff above owns emission.
                }
                HostEvent::Sixel { .. } => {}
            }
        }

        attention::drain(
            &mut self.tabs,
            &mut self.stashed_panes,
            active_visible,
            was_same_active,
            &mut self.frame_buffer,
        );
        self.prev_active_key = Some(active_visible);

        let _ = self.host_stdout.flush(&self.frame_buffer)?;

        self.compositor.damage.clear();
        self.needs_render = false;
        Ok(())
    }

    /// Dispatch one line of the control plane. docs/65 Rule 3 at the socket
    /// boundary: [`ControlCommand::parse`] tokenizes once; the handlers below
    /// only ever see typed fields, so no branch re-inspects raw input.
    pub fn dispatch_control_command(&mut self, cmd_line: &str) -> String {
        let cmd = match ControlCommand::parse(cmd_line) {
            Ok(cmd) => cmd,
            Err(err) => return err.to_json(),
        };

        match cmd {
            ControlCommand::ListTabs => {
                let attention = attention::tab_attention(&self.tabs, self.active_tab_idx);
                let mut list = Vec::new();
                for (idx, tab) in self.tabs.iter().enumerate() {
                    let att = attention
                        .get(idx)
                        .copied()
                        .flatten()
                        .map(|a| format!(r#""{}""#, a.as_str()))
                        .unwrap_or_else(|| "null".to_string());
                    list.push(format!(
                        r#"{{"id":{},"title":"{}","active":{},"attention":{}}}"#,
                        tab.id,
                        tab.title,
                        idx == self.active_tab_idx,
                        att
                    ));
                }
                format!(r#"{{"status":"ok","tabs":[{}]}}"#, list.join(","))
            }
            ControlCommand::NewTab { title } => match self.create_new_tab(title.as_deref()) {
                Ok(new_id) => format!(r#"{{"status":"ok","tab_id":{}}}"#, new_id),
                Err(e) => format!(r#"{{"status":"error","message":"{}"}}"#, e),
            },
            ControlCommand::RenameTab { title } => {
                self.tabs[self.active_tab_idx].title = title.clone();
                self.tab_bar.mark_dirty();
                self.needs_render = true;
                self.update_host_window_title();
                format!(r#"{{"status":"ok","title":"{}"}}"#, title)
            }
            ControlCommand::SelectTab { tab_id } => {
                if let Some(target_id) = tab_id
                    && let Some(pos) = self.tabs.iter().position(|t| t.id == target_id)
                {
                    self.switch_to_tab(pos);
                    return r#"{"status":"ok"}"#.to_string();
                }
                r#"{"status":"error","message":"tab not found"}"#.to_string()
            }
            ControlCommand::CloseTab { tab_id } => {
                if self.tabs.len() <= 1 {
                    return r#"{"status":"error","message":"cannot close last tab"}"#.to_string();
                }
                let target_id = tab_id.or_else(|| self.tabs.get(self.active_tab_idx).map(|t| t.id));
                if let Some(tid) = target_id
                    && let Some(pos) = self.tabs.iter().position(|t| t.id == tid)
                {
                    self.close_tab(pos);
                    return r#"{"status":"ok"}"#.to_string();
                }
                r#"{"status":"error","message":"tab not found"}"#.to_string()
            }
            ControlCommand::ChooseTree => {
                self.open_choose_tree();
                r#"{"status":"ok","message":"choose-tree opened"}"#.to_string()
            }
            ControlCommand::ListTree => {
                let mut tabs_json = Vec::new();
                for (tab_idx, tab) in self.tabs.iter().enumerate() {
                    let mut panes_json = Vec::new();
                    let mut pane_ids: Vec<u32> = tab.panes.keys().copied().collect();
                    pane_ids.sort();
                    for &p_id in &pane_ids {
                        let pane = &tab.panes[&p_id];
                        let proc_name = get_pane_process_name(&pane.pty_master)
                            .unwrap_or_else(|| "shell".to_string());
                        // Raw per-pane attention (no watched-filter): external
                        // panels want every signal, not just the tab-bar subset.
                        let att = attention::pane_attention(pane)
                            .map(|a| format!(r#""{}""#, a.as_str()))
                            .unwrap_or_else(|| "null".to_string());
                        panes_json.push(format!(
                            r#"{{"id":{},"active":{},"process":"{}","width":{},"height":{},"attention":{}}}"#,
                            p_id,
                            p_id == tab.active_pane_id,
                            proc_name,
                            pane.viewport.width,
                            pane.viewport.height,
                            att
                        ));
                    }
                    tabs_json.push(format!(
                        r#"{{"id":{},"title":"{}","active":{},"panes":[{}]}}"#,
                        tab.id,
                        tab.title,
                        tab_idx == self.active_tab_idx,
                        panes_json.join(",")
                    ));
                }
                format!(
                    r#"{{"status":"ok","pid":{},"terminal_pid":{},"tty":"{}","session":{{"pid":{},"terminal_pid":{},"tty":"{}"}},"tree":[{}]}}"#,
                    self.pid,
                    self.terminal_pid,
                    self.tty,
                    self.pid,
                    self.terminal_pid,
                    self.tty,
                    tabs_json.join(",")
                )
            }
            ControlCommand::Session => {
                format!(
                    r#"{{"status":"ok","pid":{},"terminal_pid":{},"tty":"{}","session":{{"pid":{},"terminal_pid":{},"tty":"{}"}}}}"#,
                    self.pid, self.terminal_pid, self.tty, self.pid, self.terminal_pid, self.tty
                )
            }
            ControlCommand::ListPanes { all } => {
                let mut list = Vec::new();
                if all {
                    for (tab_idx, tab) in self.tabs.iter().enumerate() {
                        let is_active_tab = tab_idx == self.active_tab_idx;
                        let mut pids: Vec<u32> = tab.panes.keys().copied().collect();
                        pids.sort();
                        for id in pids {
                            let pane = &tab.panes[&id];
                            let proc_name = get_pane_process_name(&pane.pty_master)
                                .unwrap_or_else(|| "shell".to_string());
                            list.push(format!(
                                r#"{{"id":{},"tab_id":{},"process":"{}","x":{},"y":{},"width":{},"height":{},"active":{}}}"#,
                                id,
                                tab.id,
                                proc_name,
                                pane.viewport.x,
                                pane.viewport.y,
                                pane.viewport.width,
                                pane.viewport.height,
                                is_active_tab && id == tab.active_pane_id,
                            ));
                        }
                    }
                } else {
                    let active_tab = &self.tabs[self.active_tab_idx];
                    for (id, pane) in &active_tab.panes {
                        list.push(format!(
                            r#"{{"id":{},"x":{},"y":{},"width":{},"height":{},"active":{},"bytes":{},"cursor_col":{},"cursor_row":{}}}"#,
                            id,
                            pane.viewport.x,
                            pane.viewport.y,
                            pane.viewport.width,
                            pane.viewport.height,
                            *id == active_tab.active_pane_id,
                            self.bytes_ingested,
                            pane.grid.cursor_col(),
                            pane.grid.cursor_row(),
                        ));
                    }
                }
                format!(
                    r#"{{"status":"ok","pid":{},"terminal_pid":{},"tty":"{}","session":{{"pid":{},"terminal_pid":{},"tty":"{}"}},"panes":[{}]}}"#,
                    self.pid,
                    self.terminal_pid,
                    self.tty,
                    self.pid,
                    self.terminal_pid,
                    self.tty,
                    list.join(",")
                )
            }
            ControlCommand::SplitPane { axis } => {
                let active_tab = &self.tabs[self.active_tab_idx];
                let new_pane_id = self.next_pane_id;
                let tab_id = active_tab.id;
                let (active_w, active_h) = self.active_pane_size();
                let size = axis.second_pane_size(GridSize::new(
                    active_w as usize,
                    active_h as usize,
                ));
                let cwd = self.active_pane_cwd();
                match crate::pty::open_nonblocking_pty(size.width as u16, size.height as u16) {
                    Ok(pair) => {
                        let child_pid = match crate::pty::spawn_login_shell(
                            pair.slave,
                            &self.sock_path,
                            new_pane_id,
                            tab_id,
                            cwd.as_deref(),
                        ) {
                            Ok(pid) => pid,
                            Err(e) => return format!(r#"{{"status":"error","message":"{}"}}"#, e),
                        };
                        match self.split_active_pane(child_pid, axis, pair.master) {
                            Ok(id) => format!(r#"{{"status":"ok","pane_id":{}}}"#, id),
                            Err(e) => format!(r#"{{"status":"error","message":"{}"}}"#, e),
                        }
                    }
                    Err(e) => format!(r#"{{"status":"error","message":"{}"}}"#, e),
                }
            }
            ControlCommand::Focus { query } => {
                let query = query.as_str();

                // 1. Try parsing as numeric ID
                if let Ok(num) = query.parse::<u32>() {
                    // Check if matching any pane across all tabs
                    for (tab_idx, tab) in self.tabs.iter_mut().enumerate() {
                        if tab.panes.contains_key(&num) {
                            let tab_id = tab.id;
                            tab.active_pane_id = num;
                            self.switch_to_tab(tab_idx);
                            self.close_choose_tree();
                            self.needs_render = true;
                            return format!(
                                r#"{{"status":"ok","focused_pane":{},"tab_id":{}}}"#,
                                num, tab_id
                            );
                        }
                    }

                    // Check if matching tab ID
                    if let Some(pos) = self.tabs.iter().position(|t| t.id == num) {
                        self.switch_to_tab(pos);
                        self.close_choose_tree();
                        self.needs_render = true;
                        return format!(r#"{{"status":"ok","focused_tab":{}}}"#, num);
                    }
                }

                // 2. Try matching tab title (e.g. "logs" or "#logs")
                let query_clean = query.trim_start_matches('#');
                if let Some(pos) = self.tabs.iter().position(|t| {
                    t.title.eq_ignore_ascii_case(query)
                        || t.title
                            .trim_start_matches('#')
                            .eq_ignore_ascii_case(query_clean)
                }) {
                    let tab_id = self.tabs[pos].id;
                    self.switch_to_tab(pos);
                    self.close_choose_tree();
                    self.needs_render = true;
                    return format!(r#"{{"status":"ok","focused_tab":{}}}"#, tab_id);
                }

                // 3. Try matching pane process name
                for (tab_idx, tab) in self.tabs.iter_mut().enumerate() {
                    for (&p_id, pane) in &tab.panes {
                        let proc_name = get_pane_process_name(&pane.pty_master).or_else(|| {
                            pane.program_status
                                .root
                                .as_ref()
                                .and_then(|r| r.app.clone().or_else(|| r.title.clone()))
                        });
                        if let Some(name) = proc_name {
                            if name.eq_ignore_ascii_case(query) {
                                let tab_id = tab.id;
                                tab.active_pane_id = p_id;
                                self.switch_to_tab(tab_idx);
                                self.close_choose_tree();
                                self.needs_render = true;
                                return format!(
                                    r#"{{"status":"ok","focused_pane":{},"process":"{}","tab_id":{}}}"#,
                                    p_id, name, tab_id
                                );
                            }
                        }
                    }
                }

                format!(
                    r#"{{"status":"error","message":"target '{}' not found"}}"#,
                    query
                )
            }
            ControlCommand::ClosePane { pane_id } => {
                let pid = pane_id.unwrap_or_else(|| {
                    self.tabs
                        .get(self.active_tab_idx)
                        .map(|t| t.active_pane_id)
                        .unwrap_or(0)
                });
                self.close_pane_and_check_exit(pid);
                format!(r#"{{"status":"ok","closed_pane":{}}}"#, pid)
            }
            ControlCommand::StashPane => match self.stash_active_pane() {
                Ok(pid) => format!(r#"{{"status":"ok","stashed_pane":{}}}"#, pid),
                Err(e) => format!(r#"{{"status":"error","message":"{}"}}"#, e),
            },
            ControlCommand::RestorePane { pane_id } => match self.restore_stashed_pane(pane_id) {
                Ok(p) => format!(r#"{{"status":"ok","restored_pane":{}}}"#, p),
                Err(e) => format!(r#"{{"status":"error","message":"{}"}}"#, e),
            },
            ControlCommand::FlipSplit => match self.toggle_active_split_axis() {
                Ok(new_axis) => format!(r#"{{"status":"ok","new_axis":"{:?}"}}"#, new_axis),
                Err(e) => format!(r#"{{"status":"error","message":"{}"}}"#, e),
            },
            ControlCommand::SwapPane => match self.swap_active_pane() {
                Ok(_) => r#"{"status":"ok","message":"swapped sibling panes"}"#.to_string(),
                Err(e) => format!(r#"{{"status":"error","message":"{}"}}"#, e),
            },
            ControlCommand::ListStashed => {
                let mut list = Vec::new();
                for (&pid, stashed) in &self.stashed_panes {
                    let proc_name = get_pane_process_name(&stashed.pane.pty_master)
                        .unwrap_or_else(|| "task".to_string());
                    list.push(format!(
                        r#"{{"id":{},"process":"{}","origin_tab_id":{},"stashed_secs_ago":{}}}"#,
                        pid,
                        proc_name,
                        stashed.origin_tab_id,
                        stashed.stashed_at.elapsed().as_secs()
                    ));
                }
                format!(r#"{{"status":"ok","stashed_panes":[{}]}}"#, list.join(","))
            }
            ControlCommand::SetTheme { name } => {
                if let Some(t) = Theme::from_name(&name) {
                    let is_light = t.name == "light";
                    self.theme = t;
                    let notif = if is_light {
                        b"\x1b[?997;2n"
                    } else {
                        b"\x1b[?997;1n"
                    };
                    for tab in &mut self.tabs {
                        for pane in tab.panes.values_mut() {
                            pane.grid.host_mut().set_light_theme(is_light);
                            if pane.grid.modes().color_scheme_reporting() {
                                let _ = rustix::io::write(&pane.pty_master, notif);
                            }
                        }
                    }
                    for stashed in self.stashed_panes.values_mut() {
                        stashed.pane.grid.host_mut().set_light_theme(is_light);
                        if stashed.pane.grid.modes().color_scheme_reporting() {
                            let _ = rustix::io::write(&stashed.pane.pty_master, notif);
                        }
                    }
                    self.invalidate_all_panes();
                    self.needs_render = true;
                    format!(r#"{{"status":"ok","theme":"{}"}}"#, self.theme.name)
                } else {
                    r#"{"status":"error","message":"unknown theme name"}"#.to_string()
                }
            }
            ControlCommand::SendKeys { keys } => {
                let active_tab = &self.tabs[self.active_tab_idx];
                if let Some(pane) = active_tab.panes.get(&active_tab.active_pane_id) {
                    let _ = rustix::io::write(&pane.pty_master, keys.as_bytes());
                    let _ = rustix::io::write(&pane.pty_master, b"\r");
                    return r#"{"status":"ok"}"#.to_string();
                }
                r#"{"status":"error","message":"active pane not found"}"#.to_string()
            }
        }
    }
}

/// Drains up to `max_reads` chunks from `pane.pty_master` using a reusable buffer.
/// Returns `(any_read, closed, yielded)` so callers can yield fairly to stdin and sibling panes.
fn drain_pty_into_pane(
    pane: &mut Pane,
    read_buf: &mut [u8],
    bytes_ingested: &mut usize,
    governor: &mut RenderGovernor,
    max_reads: usize,
) -> (bool, bool, bool) {
    let mut any_read = false;
    let mut closed = false;
    let mut reads = 0;

    while reads < max_reads {
        match rustix::io::read(&pane.pty_master, &mut *read_buf) {
            Ok(n) if n > 0 => {
                any_read = true;
                reads += 1;
                *bytes_ingested += n;
                governor.on_pty_read(n);
                let slice = &read_buf[..n];

                let mut dispatcher = VteDispatcher {
                    grid: &mut pane.grid,
                    scrollback: &mut pane.buffer,
                    viewport: &mut pane.viewport,
                    status_store: &mut pane.program_status,
                };

                pane.parser.advance(&mut dispatcher, slice);
            }
            Ok(_) => {
                closed = true;
                break;
            }
            Err(rustix::io::Errno::AGAIN) => break,
            Err(rustix::io::Errno::IO) => {
                closed = true;
                break;
            }
            Err(_) => {
                closed = true;
                break;
            }
        }
    }

    let yielded = !closed && reads == max_reads;
    (any_read, closed, yielded)
}

// ---------------------------------------------------------------------------
// Bracketed paste (DEC mode 2004)
// ---------------------------------------------------------------------------

/// Outcome of a non-blocking PTY write.
enum WriteOutcome {
    /// Everything was accepted by the PTY input buffer.
    Drained,
    /// PTY buffer full; remainder must be retried later (per-pane `pending_out`).
    Partial(Vec<u8>),
}

/// Write as much of `data` as the PTY accepts, without ever blocking the event
/// loop. Partial writes and `EAGAIN` are expected for large pastes (the PTY
/// input buffer is only a few KB); `EIO` (child gone) drops the remainder.
fn write_all_nonblocking(fd: &OwnedFd, mut data: &[u8]) -> WriteOutcome {
    loop {
        match rustix::io::write(fd, data) {
            Ok(0) => return WriteOutcome::Drained,
            Ok(n) => {
                data = &data[n..];
                if data.is_empty() {
                    return WriteOutcome::Drained;
                }
            }
            Err(rustix::io::Errno::AGAIN) => return WriteOutcome::Partial(data.to_vec()),
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return WriteOutcome::Drained, // e.g. EIO: pane closing
        }
    }
}




impl Session {
    /// Deliver a paste to the active pane as one content unit (tmux
    /// `paste-buffer -p` semantics): framed when the child requested DEC 2004,
    /// plain bytes otherwise. Never dropped, never reordered, never truncated.
    pub fn deliver_paste(&mut self, content: &[u8]) {
        let pane_id = self.tabs[self.active_tab_idx].active_pane_id;
        let bracketed = self.tabs[self.active_tab_idx]
            .panes
            .get(&pane_id)
            .map_or(false, |pane| pane.grid.modes().bracketed_paste());
        if bracketed {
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
        let needs_flush;
        {
            let tab = &mut self.tabs[self.active_tab_idx];
            let pane = match tab.panes.get_mut(&pane_id) {
                Some(pane) => pane,
                None => return,
            };
            if pane.pending_out.is_empty() {
                match write_all_nonblocking(&pane.pty_master, data) {
                    WriteOutcome::Drained => needs_flush = false,
                    WriteOutcome::Partial(rest) => {
                        pane.pending_out = rest;
                        needs_flush = true;
                    }
                }
            } else {
                // Preserve ordering: queue behind pending output, then drain.
                pane.pending_out.extend_from_slice(data);
                let pending = std::mem::take(&mut pane.pending_out);
                match write_all_nonblocking(&pane.pty_master, &pending) {
                    WriteOutcome::Drained => {}
                    WriteOutcome::Partial(rest) => pane.pending_out = rest,
                }
                needs_flush = !pane.pending_out.is_empty();
            }
        }
        if needs_flush {
            self.arm_flush_timer();
        }
    }

    /// Arm the 25 ms repeating flush timer (no-op when already armed).
    fn arm_flush_timer(&mut self) {
        if self.flush_armed {
            return;
        }
        self.set_flush_timer(25_000_000); // 25 ms
        self.flush_armed = true;
    }

    /// Disarm the flush timer (zero interval: the event loop never wakes for it).
    fn disarm_flush_timer(&mut self) {
        if !self.flush_armed {
            return;
        }
        self.set_flush_timer(0);
        self.flush_armed = false;
    }

    fn set_flush_timer(&mut self, interval_ns: i64) {
        let ts = rustix::time::Timespec {
            tv_sec: 0,
            tv_nsec: interval_ns as _,
        };
        let spec = rustix::time::Itimerspec {
            it_interval: ts,
            it_value: ts,
        };
        let _ = rustix::time::timerfd_settime(
            &self.flush_tfd,
            rustix::time::TimerfdTimerFlags::empty(),
            &spec,
        );
    }

    /// Retry pending paste output on every pane; dispatched from the flush
    /// timerfd source. Disarms itself once everything is drained.
    pub fn flush_pending_outputs(&mut self) {
        // Drain expirations unconditionally so Level-mode readiness clears
        // (an expiration already elapsed stays readable until read, even after
        // the timer is disarmed).
        let mut expirations = 0u64;
        let _ = rustix::io::read(&self.flush_tfd, bytemuck::bytes_of_mut(&mut expirations));
        if !self.flush_armed {
            return;
        }
        let mut any_pending = false;
        for tab in &mut self.tabs {
            for pane in tab.panes.values_mut() {
                if pane.pending_out.is_empty() {
                    continue;
                }
                match write_all_nonblocking(&pane.pty_master, &pane.pending_out) {
                    WriteOutcome::Drained => pane.pending_out.clear(),
                    WriteOutcome::Partial(rest) => {
                        pane.pending_out = rest;
                        any_pending = true;
                    }
                }
            }
        }
        if !any_pending {
            self.disarm_flush_timer();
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
                    let pid_raw = pid.as_raw_pid() as u32;
                    let _ = kill_process_group(pid, Signal::HUP);
                    let _ = kill_process_group(pid, Signal::CONT);

                    if let Some(pane_id) = self.pid_to_pane.remove(&pid_raw) {
                        self.close_pane_and_check_exit(pane_id);
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use calloop::EventLoop;
    use rustix::pipe::pipe;

    #[test]
    fn test_mouse_wheel_buffer_scrolling() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let loop_handle = event_loop.handle();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout_alive = stdout_r;

        let mut session = Session::new(loop_handle, stdout_w, 120, 40, String::new());

        // Create PTY master pipe for testing
        let (pty_r, pty_w) = pipe().unwrap();
        let _keep_pty_alive = pty_r;

        let viewport = Viewport::new(0, 1, 120, 39);
        let pane_id = session.add_pane(0, pty_w, viewport).unwrap();

        // Populate pane buffer with 50 lines of history
        {
            let active_tab = &mut session.tabs[session.active_tab_idx];
            let pane = active_tab.panes.get_mut(&pane_id).unwrap();
            for i in 0..50 {
                let mut line = vec![TerminalCell::default(); 120];
                line[0].codepoint = b'A' as u32 + (i % 26) as u32;
                pane.buffer.append_line(&line);
            }
            assert_eq!(pane.viewport.scroll_offset, 0);
            assert!(pane.copy_mode.is_none());
        }

        // 1. Mouse Wheel Up at col=20, row=10 (inside pane)
        let wheel_up = MouseEvent {
            kind: MouseEventKind::Press(MouseButton::WheelUp),
            col: 20,
            row: 10,
        };
        session.handle_mouse_event(&wheel_up);

        {
            let active_tab = &session.tabs[session.active_tab_idx];
            let pane = active_tab.panes.get(&pane_id).unwrap();
            assert_eq!(pane.viewport.scroll_offset, 5);
            assert!(pane.copy_mode.is_some());
        }

        // 2. Mouse Wheel Up again
        session.handle_mouse_event(&wheel_up);
        {
            let active_tab = &session.tabs[session.active_tab_idx];
            let pane = active_tab.panes.get(&pane_id).unwrap();
            assert_eq!(pane.viewport.scroll_offset, 10);
        }

        // 3. Mouse Wheel Down at col=20, row=10
        let wheel_down = MouseEvent {
            kind: MouseEventKind::Press(MouseButton::WheelDown),
            col: 20,
            row: 10,
        };
        session.handle_mouse_event(&wheel_down);
        {
            let active_tab = &session.tabs[session.active_tab_idx];
            let pane = active_tab.panes.get(&pane_id).unwrap();
            assert_eq!(pane.viewport.scroll_offset, 5);
        }

        // 4. Mouse Wheel Down back to 0 -> returns to live view and exits copy mode
        session.handle_mouse_event(&wheel_down);
        {
            let active_tab = &session.tabs[session.active_tab_idx];
            let pane = active_tab.panes.get(&pane_id).unwrap();
            assert_eq!(pane.viewport.scroll_offset, 0);
            assert!(pane.copy_mode.is_none());
        }
    }

    #[test]
    fn test_mouse_tabbar_interaction() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let loop_handle = event_loop.handle();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout_alive = stdout_r;

        let mut session = Session::new(loop_handle, stdout_w, 120, 40, String::new());
        let _ = session.dispatch_control_command("new-tab Second");
        assert_eq!(session.tabs.len(), 2);
        assert_eq!(session.active_tab_idx, 1); // new-tab activates the new tab

        // WheelUp on Tab Bar row switches back to previous tab (Tab 0)
        let tab_row_1based = session.tab_bar.row(session.screen_rows) + 1;
        let wheel_up_tab = MouseEvent {
            kind: MouseEventKind::Press(MouseButton::WheelUp),
            col: 10,
            row: tab_row_1based,
        };
        session.handle_mouse_event(&wheel_up_tab);
        assert_eq!(session.active_tab_idx, 0);

        // WheelDown on Tab Bar row switches to next tab (Tab 1)
        let wheel_down_tab = MouseEvent {
            kind: MouseEventKind::Press(MouseButton::WheelDown),
            col: 10,
            row: tab_row_1based,
        };
        session.handle_mouse_event(&wheel_down_tab);
        assert_eq!(session.active_tab_idx, 1);
    }

    #[test]
    fn test_session_resize_propagation() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let loop_handle = event_loop.handle();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout_alive = stdout_r;

        let mut session = Session::new(loop_handle, stdout_w, 80, 24, String::new());
        let (pty_r, pty_w) = pipe().unwrap();
        let _keep_pty_alive = pty_r;

        let viewport = Viewport::new(0, 1, 80, 23);
        let pane_id = session.add_pane(0, pty_w, viewport).unwrap();

        // Host window resized to 140x50
        session.handle_resize(140, 50);

        assert_eq!(session.screen_cols, 140);
        assert_eq!(session.screen_rows, 50);

        let active_tab = &session.tabs[session.active_tab_idx];
        let pane = active_tab.panes.get(&pane_id).unwrap();
        assert_eq!(pane.viewport.width, 140);
        assert_eq!(pane.viewport.height, 49); // 50 - 1 (tab bar)
    }

    #[test]
    fn test_multipane_content_margins_and_cursor_bounds() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let loop_handle = event_loop.handle();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout_alive = stdout_r;

        let mut session = Session::new(loop_handle, stdout_w, 120, 40, String::new());
        let (pty_r1, pty_w1) = pipe().unwrap();
        let _keep_pty_alive1 = pty_r1;

        let viewport1 = Viewport::new(0, 0, 120, 39);
        let pane1_id = session.add_pane(0, pty_w1, viewport1).unwrap();

        // Initially single pane: content fills full viewport
        {
            let active_tab = &session.tabs[session.active_tab_idx];
            let pane1 = active_tab.panes.get(&pane1_id).unwrap();
            let rect = pane1.content_rect();
            assert_eq!(rect.width, 120);
            assert_eq!(rect.height, 39);
            assert_eq!((rect.x, rect.y), (0, 0));
        }

        // Split vertically with second pane (tmux style: side-by-side with single divider)
        let (pty_r2, pty_w2) = pipe().unwrap();
        let _keep_pty_alive2 = pty_r2;
        let pane2_id = session
            .split_active_pane(0, SplitAxis::Vertical, pty_w2)
            .unwrap();

        {
            let active_tab = &session.tabs[session.active_tab_idx];
            assert_eq!(active_tab.panes.len(), 2);
            let pane1 = active_tab.panes.get(&pane1_id).unwrap();
            let pane2 = active_tab.panes.get(&pane2_id).unwrap();

            // Tmux style: panes fill their entire viewport edge-to-edge without box insets
            let rect1 = pane1.content_rect();
            let rect2 = pane2.content_rect();

            assert_eq!(rect1.width, pane1.viewport.width);
            assert_eq!(rect1.height, pane1.viewport.height);
            assert_eq!(pane1.grid.width(), rect1.width as usize);
            assert_eq!(pane1.grid.height(), rect1.height as usize);

            assert_eq!(rect2.width, pane2.viewport.width);
            assert_eq!(rect2.height, pane2.viewport.height);
            assert_eq!(pane2.grid.width(), rect2.width as usize);
            assert_eq!(pane2.grid.height(), rect2.height as usize);

            // Origins are exactly at viewport origin without 1-cell box margin insets
            assert_eq!((rect1.x, rect1.y), (pane1.viewport.x, pane1.viewport.y));
            assert_eq!((rect2.x, rect2.y), (pane2.viewport.x, pane2.viewport.y));

            // Sum of widths plus single divider column must equal original 120
            assert_eq!(pane1.viewport.width + 1 + pane2.viewport.width, 120);
            assert_eq!(pane1.viewport.height, 39);
            assert_eq!(pane2.viewport.height, 39);
        }
    }

    #[test]
    fn test_split_and_vsplit_sizing_and_dividers() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let loop_handle = event_loop.handle();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout_alive = stdout_r;

        let mut session = Session::new(loop_handle, stdout_w, 120, 40, String::new());
        let (pty_r1, pty_w1) = pipe().unwrap();
        let _keep_pty_alive1 = pty_r1;

        let viewport1 = Viewport::new(0, 0, 120, 39);
        let pane1_id = session.add_pane(0, pty_w1, viewport1).unwrap();

        // 1. Vertical split (vsplit: Left & Right)
        let (pty_r2, pty_w2) = pipe().unwrap();
        let _keep_pty_alive2 = pty_r2;
        let pane2_id = session
            .split_active_pane(0, SplitAxis::Vertical, pty_w2)
            .unwrap();

        {
            let active_tab = &session.tabs[session.active_tab_idx];
            let p1 = active_tab.panes.get(&pane1_id).unwrap();
            let p2 = active_tab.panes.get(&pane2_id).unwrap();

            // Total width 120: 60 (left at x=0..60) + 1 (divider at x=60) + 59 (right at x=61..120)
            assert_eq!(p1.viewport.x, 0);
            assert_eq!(p1.viewport.width, 60);
            assert_eq!(p1.viewport.height, 39);

            assert_eq!(p2.viewport.x, 61);
            assert_eq!(p2.viewport.width, 59);
            assert_eq!(p2.viewport.height, 39);
        }

        // Render frame and verify divider at column 60
        session.render_frame().unwrap();
        for r in 0..39 {
            let row = session.compositor.front_row_mut(r);
            // Flat divider (UI decision "flat + gap, keep resize"): a space
            // painted as a themed background line — the divider CELL is still
            // allocated (geometry + drag zones intact), just never a glyph.
            assert_eq!(row[60].codepoint, ' ' as u32);
            assert_eq!(
                row[60].bg_color, session.theme.border_active,
                "col 60 must carry the divider line color on row {r}"
            );
            // Screen edges are not part of any line.
            assert_ne!(row[0].bg_color, session.theme.border_active);
            assert_ne!(row[119].bg_color, session.theme.border_active);
        }

        // 2. Horizontal split (split: Top & Bottom on active pane 2)
        let (pty_r3, pty_w3) = pipe().unwrap();
        let _keep_pty_alive3 = pty_r3;
        let pane3_id = session
            .split_active_pane(0, SplitAxis::Horizontal, pty_w3)
            .unwrap();

        {
            let active_tab = &session.tabs[session.active_tab_idx];
            let p1 = active_tab.panes.get(&pane1_id).unwrap();
            let p2 = active_tab.panes.get(&pane2_id).unwrap();
            let p3 = active_tab.panes.get(&pane3_id).unwrap();

            // Left pane remains 60x39
            assert_eq!(p1.viewport.x, 0);
            assert_eq!(p1.viewport.width, 60);
            assert_eq!(p1.viewport.height, 39);

            // Right side (width 59, height 39) is split horizontally into 19 (top) + 1 (divider at y=19) + 19 (bottom at y=20)
            assert_eq!(p2.viewport.x, 61);
            assert_eq!(p2.viewport.y, 0);
            assert_eq!(p2.viewport.width, 59);
            assert_eq!(p2.viewport.height, 19);

            assert_eq!(p3.viewport.x, 61);
            assert_eq!(p3.viewport.y, 20);
            assert_eq!(p3.viewport.width, 59);
            assert_eq!(p3.viewport.height, 19);
        }

        // Render frame and verify dividers and intersection
        session.render_frame().unwrap();
        // Horizontal divider across pane 2 and 3
        let row19 = session.compositor.front_row_mut(19);
        for c in 61..120 {
            assert_eq!(
                row19[c].codepoint, ' ' as u32,
                "Col {c} on row 19 must be a blank flat divider cell"
            );
            assert_eq!(row19[c].bg_color, session.theme.border_active);
        }
        // Vertical divider still present at col 60 (line color survives the
        // intersection: flat cells simply share the same color).
        let row10 = session.compositor.front_row_mut(10);
        assert_eq!(row10[60].codepoint, ' ' as u32);
        assert_eq!(row10[60].bg_color, session.theme.border_active);
    }

    #[test]
    fn test_resize_before_and_after_panel_split() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let loop_handle = event_loop.handle();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout_alive = stdout_r;

        // 1. Initial window launched with fallback dimensions (e.g. 80x24)
        let mut session = Session::new(loop_handle, stdout_w, 80, 24, String::new());
        let (pty_r1, pty_w1) = pipe().unwrap();
        let _keep_pty_alive1 = pty_r1;

        let viewport1 = Viewport::new(0, 0, 80, 23);
        let pane1_id = session.add_pane(0, pty_w1, viewport1).unwrap();

        // 2. Terminal emulator window configures and resizes to 160x50 (like foot Wayland mapping)
        session.handle_resize(160, 50);

        // Verify single pane expanded to 160x49
        {
            let active_tab = &session.tabs[session.active_tab_idx];
            let p1 = active_tab.panes.get(&pane1_id).unwrap();
            assert_eq!(p1.viewport.width, 160);
            assert_eq!(p1.viewport.height, 49);
            assert_eq!(p1.grid.width(), 160);
            assert_eq!(p1.grid.height(), 49);
        }

        // 3. Now split vertically: MUST use updated 160 width, NOT old 80 width!
        let (pty_r2, pty_w2) = pipe().unwrap();
        let _keep_pty_alive2 = pty_r2;
        let pane2_id = session
            .split_active_pane(0, SplitAxis::Vertical, pty_w2)
            .unwrap();

        {
            let active_tab = &session.tabs[session.active_tab_idx];
            let p1 = active_tab.panes.get(&pane1_id).unwrap();
            let p2 = active_tab.panes.get(&pane2_id).unwrap();

            // 160 total width: 80 (left) + 1 (divider at x=80) + 79 (right at x=81)
            assert_eq!(
                p1.viewport.width, 80,
                "Pane 1 must use the 160-width geometry, not old 80"
            );
            assert_eq!(
                p2.viewport.width, 79,
                "Pane 2 must use the 160-width geometry, not old 80"
            );
            assert_eq!(p1.viewport.height, 49);
            assert_eq!(p2.viewport.height, 49);

            assert_eq!(p1.grid.width(), 80);
            assert_eq!(p2.grid.width(), 79);
            assert_eq!(p1.grid.height(), 49);
            assert_eq!(p2.grid.height(), 49);
        }

        // 4. Resize again while split: 200x60
        session.handle_resize(200, 60);

        {
            let active_tab = &session.tabs[session.active_tab_idx];
            let p1 = active_tab.panes.get(&pane1_id).unwrap();
            let p2 = active_tab.panes.get(&pane2_id).unwrap();

            // 200 total width: 100 + 1 + 99
            assert_eq!(p1.viewport.width, 100);
            assert_eq!(p2.viewport.width, 99);
            assert_eq!(p1.viewport.height, 59);
            assert_eq!(p2.viewport.height, 59);

            assert_eq!(p1.grid.width(), 100);
            assert_eq!(p2.grid.width(), 99);
            assert_eq!(p1.grid.height(), 59);
            assert_eq!(p2.grid.height(), 59);
        }

        // 5. Horizontal split on active pane: MUST use updated 59 height, NOT old 49 or 23!
        let (pty_r3, pty_w3) = pipe().unwrap();
        let _keep_pty_alive3 = pty_r3;
        let pane3_id = session
            .split_active_pane(0, SplitAxis::Horizontal, pty_w3)
            .unwrap();

        {
            let active_tab = &session.tabs[session.active_tab_idx];
            let p2 = active_tab.panes.get(&pane2_id).unwrap();
            let p3 = active_tab.panes.get(&pane3_id).unwrap();

            // Height 59: 29 (top) + 1 (divider at y=29) + 29 (bottom at y=30)
            assert_eq!(p2.viewport.height, 29);
            assert_eq!(p3.viewport.height, 29);
            assert_eq!(p2.grid.height(), 29);
            assert_eq!(p3.grid.height(), 29);
        }
    }

    #[test]
    fn test_choose_tree_ui_workflow() {
        use calloop::EventLoop;

        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let loop_handle = event_loop.handle();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout_alive = stdout_r;

        let mut session = Session::new(loop_handle, stdout_w, 120, 40, String::new());

        // Tab 1: Pane 1 and Pane 2 (split)
        let (pty_r1, pty_w1) = pipe().unwrap();
        let _keep1 = pty_r1;
        let p1 = session
            .add_pane(0, pty_w1, Viewport::new(0, 0, 120, 39))
            .unwrap();

        let (pty_r2, pty_w2) = pipe().unwrap();
        let _keep2 = pty_r2;
        let p2 = session
            .split_active_pane(0, SplitAxis::Vertical, pty_w2)
            .unwrap();

        // Tab 2: Pane 3
        let _t2 = session.create_new_tab(Some("logs")).unwrap();
        let (pty_r3, pty_w3) = pipe().unwrap();
        let _keep3 = pty_r3;
        let p3 = session
            .add_pane(0, pty_w3, Viewport::new(0, 0, 120, 39))
            .unwrap();

        // Currently on Tab 2, Pane 3
        assert_eq!(session.active_tab_idx, 1);
        assert_eq!(session.tabs[1].active_pane_id, p3);

        // Open Choose Tree
        session.open_choose_tree();
        assert!(session.choose_tree.is_some());

        let tree = session.choose_tree.as_ref().unwrap();
        // Expect 2 tabs + 3 panes = 5 entries
        assert_eq!(tree.entries.len(), 5);

        // Tab 0 is entry 0
        assert_eq!(tree.entries[0].target, ChooseTreeTarget::Tab { tab_idx: 0 });
        // Tab 0 Pane 1 is entry 1
        assert_eq!(
            tree.entries[1].target,
            ChooseTreeTarget::Pane {
                tab_idx: 0,
                pane_id: p1
            }
        );
        // Tab 0 Pane 2 is entry 2
        assert_eq!(
            tree.entries[2].target,
            ChooseTreeTarget::Pane {
                tab_idx: 0,
                pane_id: p2
            }
        );
        // Tab 1 is entry 3
        assert_eq!(tree.entries[3].target, ChooseTreeTarget::Tab { tab_idx: 1 });
        // Tab 1 Pane 3 is entry 4
        assert_eq!(
            tree.entries[4].target,
            ChooseTreeTarget::Pane {
                tab_idx: 1,
                pane_id: p3
            }
        );

        // Initial selected entry should be active pane p3 (entry 4)
        assert_eq!(tree.selected_idx, 4);

        // Render frame with choose-tree open
        assert!(session.render_frame().is_ok());

        // Switch selection to Tab 0 Pane 1 (entry 1) and apply
        session.apply_choose_tree_target(ChooseTreeTarget::Pane {
            tab_idx: 0,
            pane_id: p1,
        });

        // Verify choose-tree closed and focus switched
        assert!(session.choose_tree.is_none());
        assert_eq!(session.active_tab_idx, 0);
        assert_eq!(session.tabs[0].active_pane_id, p1);
    }

    #[test]
    fn test_control_command_focus_and_tree() {
        use calloop::EventLoop;

        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let loop_handle = event_loop.handle();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout_alive = stdout_r;

        let mut session = Session::new(loop_handle, stdout_w, 120, 40, String::new());

        // Tab 1 (id 1): Pane 1
        let (pty_r1, pty_w1) = pipe().unwrap();
        let _keep1 = pty_r1;
        let p1 = session
            .add_pane(0, pty_w1, Viewport::new(0, 0, 120, 39))
            .unwrap();

        // Split Tab 1 into Pane 2
        let (pty_r2, pty_w2) = pipe().unwrap();
        let _keep2 = pty_r2;
        let p2 = session
            .split_active_pane(0, SplitAxis::Vertical, pty_w2)
            .unwrap();

        // Tab 2 (id 2, title "metrics"): Pane 3
        let _ = session.create_new_tab(Some("metrics")).unwrap();
        let (pty_r3, pty_w3) = pipe().unwrap();
        let _keep3 = pty_r3;
        let p3 = session
            .add_pane(0, pty_w3, Viewport::new(0, 0, 120, 39))
            .unwrap();

        assert_eq!(session.active_tab_idx, 1);
        assert_eq!(session.tabs[1].active_pane_id, p3);

        // 1. Cross-tab focus pane by ID via "focus <pane_id>"
        let res = session.dispatch_control_command(&format!("focus {}", p1));
        assert!(res.contains(r#"status":"ok"#), "Result was: {}", res);
        assert_eq!(session.active_tab_idx, 0, "Should have switched to Tab 0");
        assert_eq!(
            session.tabs[0].active_pane_id, p1,
            "Should have focused Pane 1"
        );

        // 2. Focus pane in current tab via "focus-pane <pane_id>"
        let res = session.dispatch_control_command(&format!("focus-pane {}", p2));
        assert!(res.contains(r#"status":"ok"#));
        assert_eq!(session.active_tab_idx, 0);
        assert_eq!(session.tabs[0].active_pane_id, p2);

        // 3. Focus tab by title via "focus metrics"
        let res = session.dispatch_control_command("focus metrics");
        assert!(res.contains(r#"status":"ok"#));
        assert_eq!(session.active_tab_idx, 1);

        // 4. Test "list-tree" returns JSON containing both tabs and all 3 panes
        let tree_res = session.dispatch_control_command("list-tree");
        assert!(tree_res.contains(r#""tree":[{"#));
        assert!(tree_res.contains(r#""title":"metrics"#));
        assert!(tree_res.contains(&format!(r#""id":{}"#, p1)));
        assert!(tree_res.contains(&format!(r#""id":{}"#, p2)));
        assert!(tree_res.contains(&format!(r#""id":{}"#, p3)));

        // 5. Test "list-panes -a" lists all 3 panes across both tabs
        let all_panes_res = session.dispatch_control_command("list-panes -a");
        assert!(all_panes_res.contains(&format!(r#""id":{}"#, p1)));
        assert!(all_panes_res.contains(&format!(r#""id":{}"#, p2)));
        assert!(all_panes_res.contains(&format!(r#""id":{}"#, p3)));

        // 6. Test "choose-tree" command opens the modal overlay
        let ct_res = session.dispatch_control_command("choose-tree");
        assert!(ct_res.contains(r#""status":"ok"#));
        assert!(session.choose_tree.is_some());
    }

    #[test]
    fn test_multipane_tab_switch_and_damage_invalidation() {
        use calloop::EventLoop;

        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let loop_handle = event_loop.handle();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout_alive = stdout_r;

        let mut session = Session::new(loop_handle, stdout_w, 100, 30, String::new());

        // Tab 0: Split into Pane 1 (left) and Pane 2 (right)
        let (pty_r1, pty_w1) = pipe().unwrap();
        let _keep1 = pty_r1;
        let p1 = session
            .add_pane(0, pty_w1, Viewport::new(0, 0, 100, 29))
            .unwrap();

        let (pty_r2, pty_w2) = pipe().unwrap();
        let _keep2 = pty_r2;
        let p2 = session
            .split_active_pane(0, SplitAxis::Vertical, pty_w2)
            .unwrap();

        // Fill Pane 1 with 'A' and Pane 2 with 'B'
        if let Some(pane1) = session.tabs[0].panes.get_mut(&p1) {
            for r in 0..pane1.grid.height() {
                for cell in pane1.grid.row_cells_mut(r) {
                    *cell = TerminalCell::new('A', 0xFFFFFFFF, 0x00000000);
                }
            }
        }
        if let Some(pane2) = session.tabs[0].panes.get_mut(&p2) {
            for r in 0..pane2.grid.height() {
                for cell in pane2.grid.row_cells_mut(r) {
                    *cell = TerminalCell::new('B', 0xFFFFFFFF, 0x00000000);
                }
            }
        }

        // Tab 1: Pane 3
        let _t2 = session.create_new_tab(Some("tab2")).unwrap();
        let (pty_r3, pty_w3) = pipe().unwrap();
        let _keep3 = pty_r3;
        let _p3 = session
            .add_pane(0, pty_w3, Viewport::new(0, 0, 100, 29))
            .unwrap();

        // Currently on Tab 1
        assert_eq!(session.active_tab_idx, 1);
        assert!(session.render_frame().is_ok());

        // Switch back to Tab 0
        session.switch_to_tab(0);
        assert_eq!(session.active_tab_idx, 0);

        // Verify that damage was marked for BOTH panes in Tab 0
        {
            let tab0 = &session.tabs[0];
            assert!(
                !tab0.panes[&p1].viewport.damage.is_empty(),
                "Pane 1 damage should be marked"
            );
            assert!(
                !tab0.panes[&p2].viewport.damage.is_empty(),
                "Pane 2 damage should be marked"
            );
        }

        // Render frame for Tab 0
        assert!(session.render_frame().is_ok());

        // Check composite front buffer:
        // Left pane region should contain 'A', right pane region should contain 'B'
        let tab0 = &session.tabs[0];
        let row5 = session.compositor.front_row(5);
        let pane1_x = tab0.panes[&p1].viewport.x as usize;
        let pane2_x = tab0.panes[&p2].viewport.x as usize;

        assert_eq!(
            row5[pane1_x].codepoint, 'A' as u32,
            "Pane 1 cell must be 'A', not blank"
        );
        assert_eq!(
            row5[pane2_x].codepoint, 'B' as u32,
            "Pane 2 cell must be 'B', not blank"
        );
    }

    #[test]
    fn test_extract_selected_text_live_and_scrollback() {
        let (pty_r, pty_w) = pipe().unwrap();
        let _keep_pty_alive = pty_r;
        let mut pane = Pane::new(1, 0, pty_w, Viewport::new(0, 0, 80, 24), 1000).unwrap();

        // Write "hello world" into row 0
        for (i, ch) in "hello world".chars().enumerate() {
            pane.grid.row_cells_mut(0)[i] = TerminalCell::new(ch, 0xFFFFFFFF, 0x00000000);
        }
        // Write "foo bar baz" into row 1
        for (i, ch) in "foo bar baz".chars().enumerate() {
            pane.grid.row_cells_mut(1)[i] = TerminalCell::new(ch, 0xFFFFFFFF, 0x00000000);
        }

        // Live selection (scroll_offset == 0)
        let single_line = pane.extract_selected_text((0, 0), (4, 0));
        assert_eq!(single_line, "hello");

        let multi_line = pane.extract_selected_text((6, 0), (6, 1));
        assert_eq!(multi_line, "world\nfoo bar");

        // Now test scrollback (scroll_offset > 0)
        let mut line0 = vec![TerminalCell::default(); 80];
        for (i, ch) in "scrollback line 0".chars().enumerate() {
            line0[i] = TerminalCell::new(ch, 0xFFFFFFFF, 0x00000000);
        }
        let mut line1 = vec![TerminalCell::default(); 80];
        for (i, ch) in "scrollback line 1".chars().enumerate() {
            line1[i] = TerminalCell::new(ch, 0xFFFFFFFF, 0x00000000);
        }
        pane.buffer.append_line(&line0);
        pane.buffer.append_line(&line1);
        pane.viewport.scroll_offset = 2; // scroll back 2 lines

        // line_idx = head (2) - (vh (24) + scroll_offset (2)) + row ...
        // Let's scroll such that start_line maps to line 0:
        // head = 2. max_scroll = 2.
        // If scroll_offset = 2, start_line = 0. row 0 -> line 0, row 1 -> line 1.
        let scroll_text = pane.extract_selected_text((0, 0), (9, 0));
        assert_eq!(scroll_text, "scrollback");
    }

    #[test]
    fn test_mouse_drag_selection_and_copy() {
        use calloop::EventLoop;

        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let loop_handle = event_loop.handle();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout_alive = stdout_r;

        let mut session = Session::new(loop_handle, stdout_w, 80, 24, String::new());
        let (pty_r, pty_w) = pipe().unwrap();
        let _keep_pty_alive = pty_r;

        let viewport = Viewport::new(0, 1, 80, 23);
        let pane_id = session.add_pane(0, pty_w, viewport).unwrap();

        // Write "rust-musl-static" into row 0
        {
            let active_tab = &mut session.tabs[session.active_tab_idx];
            let pane = active_tab.panes.get_mut(&pane_id).unwrap();
            for (i, ch) in "rust-musl-static".chars().enumerate() {
                pane.grid.row_cells_mut(0)[i] = TerminalCell::new(ch, 0xFFFFFFFF, 0x00000000);
            }
        }

        // Mouse Press at col=1, row=2 (1-based: col=1 is index 0, row=2 is viewport.y (1) + 1 = row 0)
        session.handle_mouse_event(&MouseEvent {
            kind: MouseEventKind::Press(MouseButton::Left),
            col: 1,
            row: 2,
        });

        // Mouse Drag to col=9, row=2 ("rust-musl")
        session.handle_mouse_event(&MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            col: 9,
            row: 2,
        });

        // Verify visual highlight during drag
        assert!(session.render_frame().is_ok());
        let row1 = session.compositor.front_row(1); // row 0 in pane is row 1 on screen
        assert_eq!(row1[0].bg_color, session.theme.selection_bg);
        assert_eq!(row1[8].bg_color, session.theme.selection_bg);

        // Mouse Release
        session.handle_mouse_event(&MouseEvent {
            kind: MouseEventKind::Release(MouseButton::Left),
            col: 9,
            row: 2,
        });

        assert_eq!(session.clipboard_buffer, "rust-musl");
    }

    #[test]
    fn test_mouse_drag_selection_when_scrolled() {
        use calloop::EventLoop;

        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let loop_handle = event_loop.handle();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout_alive = stdout_r;

        let mut session = Session::new(loop_handle, stdout_w, 80, 24, String::new());
        let (pty_r, pty_w) = pipe().unwrap();
        let _keep_pty_alive = pty_r;

        let viewport = Viewport::new(0, 1, 80, 23);
        let pane_id = session.add_pane(0, pty_w, viewport).unwrap();

        // Populate pane buffer with 60 lines of history
        {
            let active_tab = &mut session.tabs[session.active_tab_idx];
            let pane = active_tab.panes.get_mut(&pane_id).unwrap();
            for i in 0..60 {
                let mut line = vec![TerminalCell::default(); 80];
                let text = format!("history line {:02}", i);
                for (ci, ch) in text.chars().enumerate() {
                    line[ci] = TerminalCell::new(ch, 0xFFFFFFFF, 0x00000000);
                }
                pane.buffer.append_line(&line);
            }
        }

        // Scroll up by 10 lines
        {
            let active_tab = &mut session.tabs[session.active_tab_idx];
            let pane = active_tab.panes.get_mut(&pane_id).unwrap();
            pane.scroll_up(10);
            assert_eq!(pane.viewport.scroll_offset, 10);
        }

        // Mouse Press at col=1, row=5 (local_col=0, local_row=3, since pane_cy=1 and col/row are 1-based)
        session.handle_mouse_event(&MouseEvent {
            kind: MouseEventKind::Press(MouseButton::Left),
            col: 1,
            row: 5,
        });

        // Verify selection_anchor stores the absolute buffer line index (line 30)
        {
            let active_tab = &session.tabs[session.active_tab_idx];
            let pane = active_tab.panes.get(&pane_id).unwrap();
            let cm = pane.copy_mode.as_ref().unwrap();
            assert_eq!(cm.cursor_col, 0);
            assert_eq!(cm.cursor_row, 3);
            assert_eq!(
                cm.selection_anchor,
                Some((0, 53)),
                "Anchor must store the absolute buffer line index"
            );
        }

        // Mouse Drag to col=12, row=5 ("history line")
        session.handle_mouse_event(&MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            col: 12,
            row: 5,
        });

        // Verify visual highlight is on row 4 of the screen (1-based row 5 is index 4 in compositor)
        assert!(session.render_frame().is_ok());
        let row4 = session.compositor.front_row(4);
        assert_eq!(row4[0].bg_color, session.theme.selection_bg);
        assert_eq!(row4[11].bg_color, session.theme.selection_bg);

        // Mouse Release copies the selected text
        session.handle_mouse_event(&MouseEvent {
            kind: MouseEventKind::Release(MouseButton::Left),
            col: 12,
            row: 5,
        });

        assert_eq!(session.clipboard_buffer, "history line");
    }

    #[test]
    fn test_mouse_drag_cross_window_scrolling_selection() {
        use calloop::EventLoop;

        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let loop_handle = event_loop.handle();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout_alive = stdout_r;

        let mut session = Session::new(loop_handle, stdout_w, 80, 24, String::new());
        let (pty_r, pty_w) = pipe().unwrap();
        let _keep_pty_alive = pty_r;

        let viewport = Viewport::new(0, 1, 80, 23);
        let pane_id = session.add_pane(0, pty_w, viewport).unwrap();

        // Populate pane buffer with 100 lines of history
        {
            let active_tab = &mut session.tabs[session.active_tab_idx];
            let pane = active_tab.panes.get_mut(&pane_id).unwrap();
            for i in 0..100 {
                let mut line = vec![TerminalCell::default(); 80];
                let text = format!("long history line {:03}", i);
                for (ci, ch) in text.chars().enumerate() {
                    line[ci] = TerminalCell::new(ch, 0xFFFFFFFF, 0x00000000);
                }
                pane.buffer.append_line(&line);
            }
        }

        // 1. Mouse Press at col=1, row=15 while on live screen (scroll_offset == 0)
        // Row 15 corresponds to live grid row 13 (pane_cy=1, col/row 1-based)
        session.handle_mouse_event(&MouseEvent {
            kind: MouseEventKind::Press(MouseButton::Left),
            col: 1,
            row: 15,
        });

        // 2. Drag to the top border (row=1) multiple times to auto-scroll up into history
        // Each drag at top border scrolls up by 1 line
        for _ in 0..30 {
            session.handle_mouse_event(&MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                col: 1,
                row: 1, // top border -> auto-scrolls up
            });
        }

        // Verify that pane has scrolled up by 30 lines
        {
            let active_tab = &session.tabs[session.active_tab_idx];
            let pane = active_tab.panes.get(&pane_id).unwrap();
            assert_eq!(pane.viewport.scroll_offset, 30);
            let cm = pane.copy_mode.as_ref().unwrap();
            // Anchor must still be locked to line 100 + 13 = 113!
            assert_eq!(cm.selection_anchor, Some((0, 113)));
        }

        // 3. User releases mouse button at col=21, row=2 (top row of scrolled viewport)
        session.handle_mouse_event(&MouseEvent {
            kind: MouseEventKind::Release(MouseButton::Left),
            col: 21,
            row: 2,
        });

        // The copied text must span across multiple screens from line 47 up to line 113!
        let lines: Vec<&str> = session.clipboard_buffer.lines().collect();
        assert!(
            lines.len() >= 30,
            "Selection must span across scrolled history (actual lines: {})",
            lines.len()
        );
        assert!(lines.first().unwrap().contains("long history line"));
    }

    #[test]
    fn test_split_resize_via_keybinding_and_mouse_drag() {
        use calloop::EventLoop;

        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let loop_handle = event_loop.handle();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout_alive = stdout_r;

        let mut session = Session::new(loop_handle, stdout_w, 120, 40, String::new());

        let (pty_r1, pty_w1) = pipe().unwrap();
        let _keep1 = pty_r1;
        let p1 = session
            .add_pane(0, pty_w1, Viewport::new(0, 0, 120, 39))
            .unwrap();

        let (pty_r2, pty_w2) = pipe().unwrap();
        let _keep2 = pty_r2;
        let p2 = session
            .split_active_pane(0, SplitAxis::Vertical, pty_w2)
            .unwrap();

        // Initially: Pane 1 has width 60, Pane 2 has width 59, divider at col 60 (1-based col 61)
        {
            let tab = &session.tabs[0];
            assert_eq!(tab.panes.get(&p1).unwrap().viewport.width, 60);
            assert_eq!(tab.panes.get(&p2).unwrap().viewport.width, 59);
        }

        // 1. Keybinding resize: Resize right by 10 columns
        session.resize_active_pane(ResizeDirection::Right, 10);
        {
            let tab = &session.tabs[0];
            assert_eq!(tab.panes.get(&p1).unwrap().viewport.width, 70);
            assert_eq!(tab.panes.get(&p2).unwrap().viewport.width, 49);
            assert_eq!(tab.panes.get(&p2).unwrap().viewport.x, 71);
        }

        // 2. Keybinding resize: Resize left by 20 columns
        session.resize_active_pane(ResizeDirection::Left, 20);
        {
            let tab = &session.tabs[0];
            assert_eq!(tab.panes.get(&p1).unwrap().viewport.width, 50);
            assert_eq!(tab.panes.get(&p2).unwrap().viewport.width, 69);
            assert_eq!(tab.panes.get(&p2).unwrap().viewport.x, 51);
        }

        // 3. Mouse border dragging: Divider is at col 50 (1-based col 51)
        // Click on the divider line
        session.handle_mouse_event(&MouseEvent {
            kind: MouseEventKind::Press(MouseButton::Left),
            col: 51,
            row: 10,
        });
        assert!(
            session.split_drag.is_some(),
            "Mouse press on divider must initiate split_drag"
        );

        // Drag divider to 1-based col 81 (target_w = 80)
        session.handle_mouse_event(&MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            col: 81,
            row: 10,
        });
        {
            let tab = &session.tabs[0];
            assert_eq!(tab.panes.get(&p1).unwrap().viewport.width, 80);
            assert_eq!(tab.panes.get(&p2).unwrap().viewport.width, 39);
            assert_eq!(tab.panes.get(&p2).unwrap().viewport.x, 81);
        }

        // Release mouse button
        session.handle_mouse_event(&MouseEvent {
            kind: MouseEventKind::Release(MouseButton::Left),
            col: 81,
            row: 10,
        });
        assert!(
            session.split_drag.is_none(),
            "Mouse release must clear split_drag"
        );
    }

    #[test]
    fn test_focus_pane_direction_navigation() {
        use calloop::EventLoop;

        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let loop_handle = event_loop.handle();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout_alive = stdout_r;

        let mut session = Session::new(loop_handle, stdout_w, 120, 40, String::new());

        let (pty_r1, pty_w1) = pipe().unwrap();
        let _keep1 = pty_r1;
        let p1 = session
            .add_pane(0, pty_w1, Viewport::new(0, 0, 120, 39))
            .unwrap();

        // Split vertically: p1 (left), p2 (right)
        let (pty_r2, pty_w2) = pipe().unwrap();
        let _keep2 = pty_r2;
        let p2 = session
            .split_active_pane(0, SplitAxis::Vertical, pty_w2)
            .unwrap();

        assert_eq!(session.tabs[0].active_pane_id, p2);

        // Move Left -> p1
        session.focus_pane_direction(-1, 0);
        assert_eq!(session.tabs[0].active_pane_id, p1);

        // Move Right -> p2
        session.focus_pane_direction(1, 0);
        assert_eq!(session.tabs[0].active_pane_id, p2);

        // Split horizontally: p2 (top-right), p3 (bottom-right)
        let (pty_r3, pty_w3) = pipe().unwrap();
        let _keep3 = pty_r3;
        let p3 = session
            .split_active_pane(0, SplitAxis::Horizontal, pty_w3)
            .unwrap();
        assert_eq!(session.tabs[0].active_pane_id, p3);

        // Move Up -> p2
        session.focus_pane_direction(0, -1);
        assert_eq!(session.tabs[0].active_pane_id, p2);

        // Move Down -> p3
        session.focus_pane_direction(0, 1);
        assert_eq!(session.tabs[0].active_pane_id, p3);

        // Move Left from p3 -> p1 (overlapping full vertical span on left)
        session.focus_pane_direction(-1, 0);
        assert_eq!(session.tabs[0].active_pane_id, p1);

        // Test zoom interaction: Zoom p1, then navigate right -> should unzoom and switch to right pane
        session.toggle_zoom_active_pane();
        assert_eq!(session.tabs[0].zoomed_pane, Some(p1));

        session.focus_pane_direction(1, 0);
        assert_eq!(
            session.tabs[0].zoomed_pane, None,
            "Navigating panes must unzoom"
        );
        let active = session.tabs[0].active_pane_id;
        assert!(
            active == p2 || active == p3,
            "Navigating right must focus one of the right panes"
        );
    }

    // -----------------------------------------------------------------------
    // Bracketed paste (DEC 2004)
    // -----------------------------------------------------------------------

    /// Drain a non-blocking pipe, simulating a child reading its stdin.
    fn drain(fd: &std::os::fd::OwnedFd, into: &mut Vec<u8>, cap: usize) {
        let mut buf = [0u8; 65536];
        loop {
            match rustix::io::read(fd, &mut buf) {
                Ok(0) => break,
                Ok(n) => into.extend_from_slice(&buf[..n]),
                Err(rustix::io::Errno::AGAIN) => break,
                Err(e) => panic!("read failed: {e}"),
            }
            if into.len() >= cap {
                break;
            }
        }
    }

    #[test]
    fn test_paste_framed_delivery_when_child_requests_2004() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout = stdout_r;
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());
        let (pty_r, pty_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let pane_id = session
            .add_pane(0, pty_w, Viewport::new(0, 0, 120, 40))
            .unwrap();
        session.tabs[session.active_tab_idx]
            .panes
            .get_mut(&pane_id)
            .unwrap()
            .grid
            .modes_mut()
            .set_bracketed_paste(true);

        let key_path = session.ingest_stdin(b"\x1b[200~hello\r\nworld\x1b[201~");
        assert_eq!(
            key_path,
            Some(Vec::<u8>::new()),
            "paste bytes must not reach the key path"
        );
        assert!(!session.paste.in_paste());

        let mut received = Vec::new();
        drain(&pty_r, &mut received, usize::MAX);
        assert_eq!(received, b"\x1b[200~hello\r\nworld\x1b[201~");
    }

    #[test]
    fn test_paste_plain_delivery_when_child_opted_out() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout = stdout_r;
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());
        let (pty_r, pty_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .add_pane(0, pty_w, Viewport::new(0, 0, 120, 40))
            .unwrap();

        let key_path = session.ingest_stdin(b"\x1b[200~abc\x1b[201~");
        assert_eq!(key_path, Some(Vec::<u8>::new()));

        let mut received = Vec::new();
        drain(&pty_r, &mut received, usize::MAX);
        assert_eq!(
            received, b"abc",
            "markers must be stripped for non-bracketed children"
        );
    }

    #[test]
    fn test_paste_split_start_marker_across_reads() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout = stdout_r;
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());
        let (pty_r, pty_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .add_pane(0, pty_w, Viewport::new(0, 0, 120, 40))
            .unwrap();
        session.tabs[session.active_tab_idx]
            .panes
            .values_mut()
            .next()
            .unwrap()
            .grid
            .modes_mut()
            .set_bracketed_paste(true);

        let r1 = session.ingest_stdin(b"abc\x1b[2");
        assert_eq!(
            r1,
            Some(b"abc".to_vec()),
            "bytes before the marker are keystrokes, not paste"
        );
        assert!(
            !session.paste.in_paste(),
            "incomplete start marker must not begin paste mode yet"
        );
        assert_eq!(
            session.paste.carry(),
            b"\x1b[2".to_vec(),
            "split marker bytes held in carry"
        );

        let r2 = session.ingest_stdin(b"00~def\x1b[201~");
        assert_eq!(r2, Some(Vec::<u8>::new()));

        let mut received = Vec::new();
        drain(&pty_r, &mut received, usize::MAX);
        assert_eq!(
            received, b"\x1b[200~def\x1b[201~",
            "carry completes the marker; paste content is only 'def'"
        );
    }

    #[test]
    fn test_paste_split_end_marker_watermark() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout = stdout_r;
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());
        let (pty_r, pty_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .add_pane(0, pty_w, Viewport::new(0, 0, 120, 40))
            .unwrap();

        assert_eq!(
            session.ingest_stdin(b"\x1b[200~hello wor"),
            Some(Vec::<u8>::new())
        );
        assert_eq!(session.ingest_stdin(b"ld\x1b[20"), Some(Vec::<u8>::new()));
        assert_eq!(session.ingest_stdin(b"1~"), Some(Vec::<u8>::new()));
        assert!(!session.paste.in_paste());

        let mut received = Vec::new();
        drain(&pty_r, &mut received, usize::MAX);
        assert_eq!(
            received, b"hello world",
            "no byte may be lost at read boundaries"
        );
    }

    #[test]
    fn test_paste_empty_frame_delivered_not_dropped() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout = stdout_r;
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());
        let (pty_r, pty_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .add_pane(0, pty_w, Viewport::new(0, 0, 120, 40))
            .unwrap();
        session.tabs[session.active_tab_idx]
            .panes
            .values_mut()
            .next()
            .unwrap()
            .grid
            .modes_mut()
            .set_bracketed_paste(true);

        let key_path = session.ingest_stdin(b"\x1b[200~\x1b[201~");
        assert_eq!(key_path, Some(Vec::<u8>::new()));

        let mut received = Vec::new();
        drain(&pty_r, &mut received, usize::MAX);
        assert_eq!(
            received, b"\x1b[200~\x1b[201~",
            "empty framed paste (image-paste trigger) must be delivered"
        );
    }

    #[test]
    fn test_lone_esc_forwarded_instantly() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout = stdout_r;
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());
        let (_pty_r, pty_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .add_pane(0, pty_w, Viewport::new(0, 0, 120, 40))
            .unwrap();

        let r = session.ingest_stdin(b"\x1b");
        assert_eq!(
            r,
            Some(b"\x1b".to_vec()),
            "Esc keypress must not be held back"
        );
        assert!(session.paste.carry().is_empty());
    }

    #[test]
    fn test_paste_end_without_start_passthrough() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout = stdout_r;
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());
        let (_pty_r, pty_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .add_pane(0, pty_w, Viewport::new(0, 0, 120, 40))
            .unwrap();

        let r = session.ingest_stdin(b"hi\x1b[201~");
        assert_eq!(r, Some(b"hi\x1b[201~".to_vec()));
        assert!(!session.paste.in_paste());
    }

    #[test]
    fn test_paste_prefix_byte_is_data_not_command() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout = stdout_r;
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());
        let (pty_r, pty_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .add_pane(0, pty_w, Viewport::new(0, 0, 120, 40))
            .unwrap();

        // 0x02 (the smux prefix byte) inside a paste is content, never a command.
        let key_path = session.ingest_stdin(b"\x1b[200~a\x02b\x1b[201~");
        assert_eq!(key_path, Some(Vec::<u8>::new()));

        let mut received = Vec::new();
        drain(&pty_r, &mut received, usize::MAX);
        assert_eq!(received, b"a\x02b");
    }

    #[test]
    fn test_large_paste_pending_queue_no_truncation() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let _keep_stdout = stdout_r;
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());
        let (pty_r, pty_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .add_pane(0, pty_w, Viewport::new(0, 0, 120, 40))
            .unwrap();

        let big = vec![b'x'; 200_000];
        session.deliver_paste(&big);

        let mut received = Vec::new();
        while received.len() < big.len() {
            drain(&pty_r, &mut received, big.len());
            if received.len() >= big.len() {
                break;
            }
            // Simulate the flush timer tick (25 ms in production).
            session.flush_pending_outputs();
        }
        assert_eq!(
            received.len(),
            big.len(),
            "large paste must not be truncated by EAGAIN"
        );
        assert!(
            session.tabs[session.active_tab_idx]
                .panes
                .values_mut()
                .next()
                .unwrap()
                .pending_out
                .is_empty()
        );
    }

    #[test]
    fn test_stash_active_pane_and_restore_as_split() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (_stdout_r, stdout_w) = pipe().unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());

        // Add 2 panes
        let (_r1, w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .add_pane(101, w1, Viewport::new(0, 1, 120, 39))
            .unwrap();

        let (_r2, w2) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .split_active_pane(102, SplitAxis::Vertical, w2)
            .unwrap();

        assert_eq!(session.tabs[0].panes.len(), 2);
        let active_id = session.tabs[0].active_pane_id;

        // 1. Stash the active pane
        let stashed_id = session
            .stash_active_pane()
            .expect("stashing active pane should succeed");
        assert_eq!(stashed_id, active_id);
        assert_eq!(session.tabs[0].panes.len(), 1);
        assert!(session.stashed_panes.contains_key(&stashed_id));

        // 2. The remaining pane should now occupy the full layout
        let remaining_id = session.tabs[0].active_pane_id;
        assert_ne!(remaining_id, stashed_id);
        let remaining_pane = &session.tabs[0].panes[&remaining_id];
        assert_eq!(remaining_pane.viewport.width, 120);

        // 3. Restore the stashed pane
        let restored_id = session
            .restore_stashed_pane(stashed_id)
            .expect("restore should succeed");
        assert_eq!(restored_id, stashed_id);
        assert_eq!(session.tabs[0].panes.len(), 2);
        assert!(!session.stashed_panes.contains_key(&stashed_id));
    }

    #[test]
    fn test_stash_only_pane_guard_rejected() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (_stdout_r, stdout_w) = pipe().unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());

        let (_r1, w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .add_pane(101, w1, Viewport::new(0, 1, 120, 39))
            .unwrap();

        // Stashing the only pane in the only tab must be rejected
        assert_eq!(session.tabs[0].panes.len(), 1);
        let res = session.stash_active_pane();
        assert!(res.is_err());
        assert_eq!(session.tabs[0].panes.len(), 1);
        assert!(session.stashed_panes.is_empty());
    }

    #[test]
    fn test_stashed_pane_shows_in_choose_tree_and_restores() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (_stdout_r, stdout_w) = pipe().unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());

        let (_r1, w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .add_pane(101, w1, Viewport::new(0, 1, 60, 39))
            .unwrap();

        let (_r2, w2) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .split_active_pane(102, SplitAxis::Vertical, w2)
            .unwrap();

        let stashed_id = session.stash_active_pane().unwrap();

        // Open choose_tree
        session.open_choose_tree();
        assert!(session.choose_tree.is_some());

        let tree = session.choose_tree.as_ref().unwrap();
        let stashed_target = tree.entries.iter().find_map(|e| match e.target {
            ChooseTreeTarget::StashedPane { pane_id } => Some(pane_id),
            _ => None,
        });
        assert_eq!(stashed_target, Some(stashed_id));

        // Apply target restores the pane
        session.apply_choose_tree_target(ChooseTreeTarget::StashedPane {
            pane_id: stashed_id,
        });
        assert!(session.choose_tree.is_none());
        assert_eq!(session.tabs[0].panes.len(), 2);
        assert!(session.stashed_panes.is_empty());
    }

    #[test]
    fn test_theme_control_command() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (_stdout_r, stdout_w) = pipe().unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());

        let resp = session.dispatch_control_command("set-theme tokyo-night");
        assert!(resp.contains("\"status\":\"ok\""));
        assert_eq!(session.theme.name, "tokyo-night");

        let resp = session.dispatch_control_command("set-theme light");
        assert!(resp.contains("\"status\":\"ok\""));
        assert_eq!(session.theme.name, "light");

        let resp = session.dispatch_control_command("set-theme catppuccin");
        assert!(resp.contains("\"status\":\"ok\""));
        assert_eq!(session.theme.name, "catppuccin-mocha");

        let resp = session.dispatch_control_command("set-theme gruvbox");
        assert!(resp.contains("\"status\":\"ok\""));
        assert_eq!(session.theme.name, "gruvbox-dark");

        let resp = session.dispatch_control_command("set-theme nord");
        assert!(resp.contains("\"status\":\"ok\""));
        assert_eq!(session.theme.name, "nord");

        let resp = session.dispatch_control_command("set-theme ansi");
        assert!(resp.contains("\"status\":\"ok\""));
        assert_eq!(session.theme.name, "ansi-default");

        let resp = session.dispatch_control_command("set-theme nonexistent");
        assert!(resp.contains("\"status\":\"error\""));

        let resp_rename = session.dispatch_control_command("rename-tab my-custom-tab");
        assert!(resp_rename.contains("\"status\":\"ok\""));
        assert_eq!(session.tabs[session.active_tab_idx].title, "my-custom-tab");
    }

    #[test]
    fn test_stashed_pane_preserves_origin_horizontal_split() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (_stdout_r, stdout_w) = pipe().unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 280, 40, String::new());

        let (_r1, w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .add_pane(101, w1, Viewport::new(0, 1, 280, 39))
            .unwrap();

        let (_r2, w2) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .split_active_pane(102, SplitAxis::Horizontal, w2)
            .unwrap();

        let bottom_id = session.tabs[0].active_pane_id;
        assert_eq!(session.tabs[0].panes[&bottom_id].viewport.width, 280);

        let stashed_id = session.stash_active_pane().unwrap();
        assert_eq!(stashed_id, bottom_id);
        assert_eq!(
            session.stashed_panes[&stashed_id].origin_axis,
            Some(SplitAxis::Horizontal)
        );

        let restored_id = session.restore_stashed_pane(stashed_id).unwrap();
        assert_eq!(restored_id, stashed_id);

        // Crucial invariant: Restored pane must restore as Horizontal split (width 280), NOT vertical!
        assert_eq!(session.tabs[0].panes[&restored_id].viewport.width, 280);
        assert_eq!(session.tabs[0].panes.len(), 2);
    }

    #[test]
    fn test_toggle_split_and_swap_control_command() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (_stdout_r, stdout_w) = pipe().unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());

        let (_r1, w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .add_pane(101, w1, Viewport::new(0, 1, 120, 39))
            .unwrap();

        let (_r2, w2) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .split_active_pane(102, SplitAxis::Horizontal, w2)
            .unwrap();

        let resp = session.dispatch_control_command("flip-split");
        assert!(resp.contains("\"status\":\"ok\""));
        assert!(resp.contains("\"new_axis\":\"Vertical\""));

        let resp2 = session.dispatch_control_command("flip-split");
        assert!(resp2.contains("\"status\":\"ok\""));
        assert!(resp2.contains("\"new_axis\":\"Horizontal\""));

        let resp3 = session.dispatch_control_command("swap-pane");
        assert!(resp3.contains("\"status\":\"ok\""));
    }

    #[test]
    fn test_handle_child_exit_closes_pane_and_cleans_mapping() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (_stdout_r, stdout_w) = pipe().unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());

        let (_r1, w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .add_pane(101, w1, Viewport::new(0, 1, 120, 39))
            .unwrap();

        let (_r2, w2) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        session
            .split_active_pane(102, SplitAxis::Vertical, w2)
            .unwrap();

        assert_eq!(session.tabs[0].panes.len(), 2);
        let pane2_id = session.tabs[0].active_pane_id;

        // Simulate child process exit via handle_child_exit
        session.handle_child_exit(pane2_id);

        // Pane 2 should be cleanly closed and removed from both panes and pid_to_pane
        assert_eq!(session.tabs[0].panes.len(), 1);
        assert!(!session.pid_to_pane.contains_key(&102));
        assert_eq!(
            session.tabs[0]
                .panes
                .values()
                .next()
                .unwrap()
                .viewport
                .width,
            120
        );
    }

    #[test]
    fn test_focus_reporting_emits_focus_in_and_out() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (_stdout_r, stdout_w) = pipe().unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());

        let (r1, w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p1 = session
            .add_pane(101, w1, Viewport::new(0, 1, 60, 39))
            .unwrap();

        let (r2, w2) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p2 = session
            .split_active_pane(102, SplitAxis::Vertical, w2)
            .unwrap();

        // Enable Mode 1004 (Focus Reporting) on both panes
        session.tabs[0]
            .panes
            .get_mut(&p1)
            .unwrap()
            .grid
            .modes_mut()
            .set_focus_reporting(true);
        session.tabs[0]
            .panes
            .get_mut(&p2)
            .unwrap()
            .grid
            .modes_mut()
            .set_focus_reporting(true);

        // Drain any initial bytes from pipes
        let mut buf = [0u8; 64];
        let _ = rustix::io::read(&r1, &mut buf);
        let _ = rustix::io::read(&r2, &mut buf);

        // Switch focus from p2 back to p1
        session.update_pane_focus(p2, p1);

        // p2 must have received FocusOut (\x1b[O)
        let n = rustix::io::read(&r2, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x1b[O");

        // p1 must have received FocusIn (\x1b[I)
        let n = rustix::io::read(&r1, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x1b[I");
    }

    #[test]
    fn test_active_pane_cwd_resolution() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (_stdout_r, stdout_w) = pipe().unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());

        let (_r1, w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p1 = session
            .add_pane(101, w1, Viewport::new(0, 1, 120, 39))
            .unwrap();

        // Initially no cwd
        assert_eq!(session.active_pane_cwd(), None);

        // Simulate shell emitting OSC 7 for /tmp
        session.tabs[0]
            .panes
            .get_mut(&p1)
            .unwrap()
            .grid
            .host_mut()
            .set_cwd(Some(std::path::PathBuf::from("/tmp")));
        assert_eq!(
            session.active_pane_cwd(),
            Some(std::path::PathBuf::from("/tmp"))
        );
    }

    #[test]
    fn test_session_metadata_in_ipc_and_osc2_title() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) = pipe().unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 120, 40, String::new());

        let (_r1, w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let _p1 = session
            .add_pane(101, w1, Viewport::new(0, 1, 120, 39))
            .unwrap();

        assert_eq!(session.pid, std::process::id());
        assert!(session.terminal_pid > 0);

        let expected_pid = format!(r#""pid":{}"#, session.pid);
        let expected_ppid = format!(r#""terminal_pid":{}"#, session.terminal_pid);

        let tree_res = session.dispatch_control_command("list-tree");
        assert!(tree_res.contains(&expected_pid));
        assert!(tree_res.contains(&expected_ppid));
        assert!(tree_res.contains(r#""tty":"#));
        assert!(tree_res.contains(r#""session":{"#));

        let panes_res = session.dispatch_control_command("list-panes");
        assert!(panes_res.contains(&expected_pid));
        assert!(panes_res.contains(&expected_ppid));
        assert!(panes_res.contains(r#""tty":"#));
        assert!(panes_res.contains(r#""session":{"#));

        let session_res = session.dispatch_control_command("get-session");
        assert!(session_res.contains(&expected_pid));
        assert!(session_res.contains(&expected_ppid));
        assert!(session_res.contains(r#""tty":"#));
        assert!(session_res.contains(r#""session":{"#));

        session.update_host_window_title();
        let mut buf = [0u8; 256];
        let n = rustix::io::read(&stdout_r, &mut buf).unwrap();
        let emitted = String::from_utf8_lossy(&buf[..n]);
        assert!(
            emitted.contains("\x1b]2;smux"),
            "Expected OSC 2 title sequence, got {:?}",
            emitted
        );
    }

    #[test]
    fn test_drain_pty_fair_quantum_yields_and_resumes() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (_stdout_r, stdout_w) = pipe().unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 80, 24, String::new());

        let (r1, w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p1 = session
            .add_pane(101, r1, Viewport::new(0, 0, 80, 23))
            .unwrap();

        let payload = vec![b'A'; 12 * 1024];
        rustix::io::write(&w1, &payload).unwrap();

        let mut small_buf = [0u8; 4096];
        let pane = session.tabs[0].panes.get_mut(&p1).unwrap();
        let (any_read, closed, yielded) = drain_pty_into_pane(
            pane,
            &mut small_buf,
            &mut session.bytes_ingested,
            &mut session.governor,
            2,
        );
        assert!(any_read);
        assert!(!closed);
        assert!(yielded, "Expected quantum yield after 2 full reads");
        assert_eq!(session.bytes_ingested, 8192);

        let (any_read2, closed2, yielded2) = drain_pty_into_pane(
            pane,
            &mut small_buf,
            &mut session.bytes_ingested,
            &mut session.governor,
            2,
        );
        assert!(any_read2);
        assert!(!closed2);
        assert!(
            !yielded2,
            "Remaining 4096 bytes should drain and hit EAGAIN without yielding"
        );
        assert_eq!(session.bytes_ingested, 12 * 1024);
    }

    #[test]
    fn test_tab_bar_dirty_latch_skips_redundant_redraw() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (_stdout_r, stdout_w) = pipe().unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 80, 24, String::new());

        let (_r1, w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let _p1 = session
            .add_pane(101, w1, Viewport::new(0, 0, 80, 23))
            .unwrap();

        assert!(session.tab_bar.is_dirty());
        session.render_frame().unwrap();
        assert!(!session.tab_bar.is_dirty());

        // Pane-only render should keep tab_bar_dirty == false
        session.needs_render = true;
        session.render_frame().unwrap();
        assert!(!session.tab_bar.is_dirty());

        // Renaming tab marks tab_bar_dirty == true again
        let _ = session.dispatch_control_command("rename-tab dev");
        assert!(session.tab_bar.is_dirty());
        session.render_frame().unwrap();
        assert!(!session.tab_bar.is_dirty());
    }

    #[test]
    fn test_horizontal_split_preserves_top_pane_scrollback() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (_stdout_r, stdout_w) = pipe().unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 80, 25, String::new());

        let (_r1, w1) = pipe().unwrap();
        let p1 = session
            .add_pane(0, w1, Viewport::new(0, 0, 80, 24))
            .unwrap();

        // Populate 20 lines in pane 1 (rows 0..20)
        {
            use crate::parser::TerminalHandler;
            let mut status = crate::osc_7501::PaneRecordStore::new();
            let pane1 = session.tabs[0].panes.get_mut(&p1).unwrap();
            let mut dispatcher = VteDispatcher {
                grid: &mut pane1.grid,
                scrollback: &mut pane1.buffer,
                viewport: &mut pane1.viewport,
                status_store: &mut status,
            };
            for i in 0..20 {
                let line = format!("line-{i:02}");
                for ch in line.chars() {
                    dispatcher.print(ch);
                }
                if i < 19 {
                    dispatcher.execute(b'\r');
                    dispatcher.execute(b'\n');
                }
            }
            assert_eq!(pane1.buffer.head(), 0);
            assert_eq!(pane1.grid.cursor_row(), 19);
        }

        // Split horizontally: top pane shrinks from 24 rows down to ~12 rows
        let (_r2, w2) = pipe().unwrap();
        let _p2 = session
            .split_active_pane(0, SplitAxis::Horizontal, w2)
            .unwrap();

        let pane1 = session.tabs[0].panes.get(&p1).unwrap();
        let new_h = pane1.grid.height();
        assert!(
            new_h < 20,
            "top pane should have shrunk below 20 rows, got {new_h}"
        );

        // Overflow top lines must have been pushed into scrollback (none lost)
        let expected_scrolled = 20 - new_h;
        assert_eq!(pane1.buffer.head(), expected_scrolled);
        assert_eq!(pane1.grid.cursor_row(), new_h - 1);

        // Verify line-00 is preserved at the start of scrollback and line-19 is at the bottom of the live grid
        let first_sb: String = pane1
            .buffer
            .get_line(0)
            .iter()
            .take(7)
            .filter_map(|c| char::from_u32(c.codepoint))
            .collect();
        assert_eq!(first_sb, "line-00");
        let last_live: String = pane1
            .grid
            .row_cells(new_h - 1)
            .iter()
            .take(7)
            .filter_map(|c| char::from_u32(c.codepoint))
            .collect();
        assert_eq!(last_live, "line-19");
    }

    // ---- Layout ownership regressions (docs/65 Rule 6) -------------------

    fn bar_text(session: &Session) -> String {
        let row = session.tab_bar_rect().y as usize;
        session
            .compositor
            .front_row(row)
            .iter()
            .filter_map(|c| char::from_u32(c.codepoint))
            .collect()
    }

    fn assert_host_in_sync(session: &Session) {
        for row in 0..session.screen_rows as usize {
            assert_eq!(
                session.compositor.front_row(row),
                session.compositor.back_row(row),
                "row {row} was never emitted to the host: front/back diverged"
            );
        }
    }

    /// A pane rect that reaches into the chrome row (what a stale layout
    /// looks like) must be clipped, never painted over the bar.
    #[test]
    fn oversized_pane_cannot_paint_the_tab_bar_row() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (_stdout_r, stdout_w) = pipe().unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 80, 24, String::new());
        let (_r1, w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p1 = session
            .add_pane(0, w1, Viewport::new(0, 0, 80, 23))
            .unwrap();

        session.render_frame().unwrap();
        let bar_row = session.tab_bar_rect().y as usize;
        let clean: Vec<TerminalCell> = session.compositor.front_row(bar_row).to_vec();

        let pane = session.tabs[0].panes.get_mut(&p1).unwrap();
        pane.apply_rect(Rect::new(0, 0, 80, 24));
        pane.viewport.damage.mark_all(24);
        session.tab_bar.mark_dirty();
        session.needs_render = true;
        session.render_frame().unwrap();

        assert_eq!(
            session.compositor.front_row(bar_row),
            clean.as_slice(),
            "pane content must never reach the chrome row"
        );
    }

    /// Closing tabs must blank the columns the closed labels occupied — the
    /// reported "stray 2 after closing tabs" artifact, reproduced at the
    /// compositor level where the stale glyph used to hide.
    #[test]
    fn closing_tabs_never_leaves_stale_labels_in_the_bar() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (_stdout_r, stdout_w) = pipe().unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 80, 24, String::new());
        for _ in 1..5 {
            session.create_new_tab(None).unwrap();
        }
        session.render_frame().unwrap();

        for _ in 0..3 {
            session.close_tab(1);
            session.render_frame().unwrap();
            assert_host_in_sync(&session);
        }

        let text = bar_text(&session);
        assert!(text.contains("#1") && text.contains("#5"), "got {text:?}");
        for stale in ["#2", "#3", "#4"] {
            assert!(!text.contains(stale), "stale label {stale:?} in {text:?}");
        }
    }

    /// Tab identity is monotonic: closing tab 2 must not let the next tab
    /// reuse id 2 while another tab still answers to it.
    #[test]
    fn tab_ids_stay_unique_after_close_and_create() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (_stdout_r, stdout_w) = pipe().unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 80, 24, String::new());
        for _ in 1..5 {
            session.create_new_tab(None).unwrap();
        }
        assert_eq!(session.create_new_tab(None).unwrap(), 6);
        session.close_tab(2);
        let fresh = session.create_new_tab(None).unwrap();
        assert_eq!(fresh, 7, "ids are allocated once, never recycled");
        assert_eq!(session.tabs.iter().filter(|t| t.id == fresh).count(), 1);
        let mut ids: Vec<u32> = session.tabs.iter().map(|t| t.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), session.tabs.len(), "duplicate tab ids: {ids:?}");
    }
}

#[cfg(test)]
mod attention_tests {
    use super::*;
    use crate::parser::SmuxParser;
    use crate::vte::VteDispatcher;
    use calloop::EventLoop;

    fn feed(pane_id: u32, session: &mut Session, bytes: &[u8]) {
        let mut parser = SmuxParser::new();
        let tab = &mut session.tabs[0];
        let pane = tab.panes.get_mut(&pane_id).unwrap();
        let mut dispatcher = VteDispatcher {
            grid: &mut pane.grid,
            scrollback: &mut pane.buffer,
            viewport: &mut pane.viewport,
            status_store: &mut pane.program_status,
        };
        parser.advance(&mut dispatcher, bytes);
    }

    fn render_and_drain(session: &mut Session, stdout_r: &OwnedFd) -> Vec<u8> {
        session.needs_render = true;
        session.render_frame().unwrap();
        let mut out = Vec::new();
        let mut buf = [0u8; 65536];
        loop {
            match rustix::io::read(stdout_r, &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
            }
        }
        out
    }

    #[test]
    fn attention_drain_attributes_background_and_routes_bells_by_focus() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) =
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 80, 24, String::new());
        let (r1, _w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let (r2, _w2) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p1 = session
            .add_pane(201, r1, Viewport::new(0, 1, 80, 23))
            .unwrap();
        let p2 = session
            .add_pane(202, r2, Viewport::new(0, 1, 80, 23))
            .unwrap();
        assert_eq!(session.tabs[0].active_pane_id, p2, "p1 is background");
        let tab_no = session.tabs[0].id;

        // 1. Background notification: emitted THIS frame, pane-attributed.
        feed(p1, &mut session, b"\x1b]9;opencode needs input\x07");
        let out = render_and_drain(&mut session, &stdout_r);
        let expected_prefix = format!("]777;notify;tab {} ", tab_no);
        assert!(
            String::from_utf8_lossy(&out).contains(&expected_prefix),
            "background OSC 9 must be re-emitted with pane attribution, got {:?}",
            String::from_utf8_lossy(&out)
        );
        assert!(String::from_utf8_lossy(&out).contains("opencode needs input"));
        assert!(
            session.tabs[0].panes[&p1]
                .grid
                .host()
                .pending_events()
                .is_empty(),
            "hidden-pane queues must drain (no stale burst on focus)"
        );

        // 2. Background bell: latched only, never forwarded to the host.
        feed(p1, &mut session, b"\x07");
        let out = render_and_drain(&mut session, &stdout_r);
        assert!(
            session.tabs[0].panes[&p1].grid.host().bell_latched(),
            "background bell must survive as badge source"
        );
        assert!(
            !out.contains(&0x07),
            "background bell must not reach the host BEL"
        );

        // IPC exposes the same derivation as the tab badge (docs/62 §2.4).
        let tabs_json = session.dispatch_control_command("list-tabs");
        assert!(
            tabs_json.contains(r#""attention":"bell""#),
            "latched background bell must surface via IPC, got {}",
            tabs_json
        );

        // 3. Focus arrives: latch consumed silently, no BEL replay.
        session.tabs[0].active_pane_id = p1;
        let out = render_and_drain(&mut session, &stdout_r);
        assert!(
            !session.tabs[0].panes[&p1].grid.host().bell_latched(),
            "visiting the pane acknowledges its bell"
        );
        assert!(!out.contains(&0x07), "no retrospective BEL replay");

        // 4. Bell while watched: forwarded raw (foot policy applies).
        feed(p1, &mut session, b"\x07");
        let out = render_and_drain(&mut session, &stdout_r);
        assert!(
            out.contains(&0x07),
            "active-pane bell must forward raw BEL to the host"
        );
        assert!(!session.tabs[0].panes[&p1].grid.host().bell_latched());

        // 5. 7501 Blocked in a hidden pane -> tab badge "⚠" painted.
        session.tabs[0].active_pane_id = p2;
        feed(
            p1,
            &mut session,
            b"\x1b]7501;state=blocked:kind=question\x07",
        );
        let out = render_and_drain(&mut session, &stdout_r);
        assert!(
            String::from_utf8_lossy(&out).contains('⚠'),
            "7501 blocked pane must badge its tab, got {:?}",
            String::from_utf8_lossy(&out)
        );

        // 6. Visiting the pane removes the badge (watched pane never badges).
        session.tabs[0].active_pane_id = p1;
        let out = render_and_drain(&mut session, &stdout_r);
        assert!(
            !String::from_utf8_lossy(&out).contains('⚠'),
            "badge must vanish once the pane is watched"
        );
    }
    #[test]
    fn background_tab_and_stashed_reads_wake_attention_drain() {
        // Regression (docs/62 §7): the drain lives in render_frame; reads that
        // only touch non-visible panes must still schedule it.
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) =
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 80, 24, String::new());

        let (r1, w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p1 = session
            .add_pane(301, r1, Viewport::new(0, 1, 80, 23))
            .unwrap();

        // Second tab WITHOUT create_new_tab (it spawns a real shell).
        session.tabs.push(Tab::new(2, "#2".to_string()));
        session.switch_to_tab(1);
        let (r2, w2) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p2 = session
            .add_pane(302, r2, Viewport::new(0, 1, 80, 23))
            .unwrap();
        session.switch_to_tab(0);

        // A. Notification from a pane in a BACKGROUND TAB.
        rustix::io::write(&w2, b"\x1b]9;opencode (tab 2) needs input\x07").unwrap();
        session.needs_render = false;
        session.handle_pty_read(p2);
        assert!(
            session.needs_render,
            "background-tab pty read must wake the attention drain"
        );
        let out = render_and_drain(&mut session, &stdout_r);
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("]777;notify;tab 2") && text.contains("needs input"),
            "background-tab notification must be emitted while AWAY, got {:?}",
            text
        );

        // B. Notification from a STASHED pane (docs/54 pool).
        session.stash_active_pane().unwrap(); // parks p1 (tab 0)
        rustix::io::write(&w1, b"\x1b]9;stashed build finished\x07").unwrap();
        session.needs_render = false;
        session.handle_pty_read(p1);
        assert!(
            session.needs_render,
            "stashed-pane pty read must wake the attention drain"
        );
        let out = render_and_drain(&mut session, &stdout_r);
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("stashed #") && text.contains("stashed build finished"),
            "stashed-pane notification must surface with attribution, got {:?}",
            text
        );
        // p1 is no longer in tab 0's map after stashing; silence unused warning paths.
        let _ = p1;
    }

    #[test]
    fn sixel_art_is_erased_by_later_unchanged_cells() {
        // docs/63 reproduction: rmpc "clears" album art by writing spaces over
        // cells the grid already believes are blank; the overlay force must
        // still re-emit them so the host deletes the pixels.
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) =
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 80, 24, String::new());
        let (r1, _w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p1 = session
            .add_pane(401, r1, Viewport::new(0, 1, 80, 23))
            .unwrap();

        feed(
            p1,
            &mut session,
            b"\x1b[4;11H\x1bP0;1;q\"1;1;40;32#0~\x1b\\",
        );
        let out1 = render_and_drain(&mut session, &stdout_r);
        let f1 = String::from_utf8_lossy(&out1);
        assert!(
            f1.contains("\x1bP0;1q\"1;1;40;32"),
            "image must be forwarded to the host"
        );
        assert!(
            session.tabs[0].panes[&p1]
                .grid
                .host()
                .sixel_overlay()
                .is_some(),
            "armed overlay must be retained after the image frame"
        );

        // Same-looking blank writes over the art area must force re-emission
        // (ECH runs of 10 cells starting at the image columns).
        feed(
            p1,
            &mut session,
            b"\x1b[4;11H          \x1b[5;11H          ",
        );
        let out2 = render_and_drain(&mut session, &stdout_r);
        let f2 = String::from_utf8_lossy(&out2);
        assert!(
            f2.contains("\x1b[10X") && f2.contains("\x1b[6;11H"),
            "unchanged blanks over live graphics must still reach the host, got {:?}",
            f2
        );
    }

    #[test]
    fn osc9_progress_mirror_is_change_only_and_clears_on_focus() {
        // Host-mirror (docs/63 pattern applied to metadata): emit on change,
        // stay silent while unchanged, clear exactly once on focus switch.
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) =
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 80, 24, String::new());
        let (r1, _w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p1 = session
            .add_pane(401, r1, Viewport::new(0, 1, 80, 23))
            .unwrap();

        feed(p1, &mut session, b"\x1b]9;4;2;50\x07");
        let out1 = render_and_drain(&mut session, &stdout_r);
        let f1 = String::from_utf8_lossy(&out1);
        assert!(
            f1.contains("\x1b]9;4;2;50\x07"),
            "progress must be emitted once, got {:?}",
            f1
        );

        let out2 = render_and_drain(&mut session, &stdout_r);
        let f2 = String::from_utf8_lossy(&out2);
        assert!(
            !f2.contains("]9;4"),
            "unchanged progress must not re-emit, got {:?}",
            f2
        );

        let (r2, _w2) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let _p2 = session
            .add_pane(402, r2, Viewport::new(0, 1, 80, 23))
            .unwrap(); // activates the new pane (no progress)
        let out3 = render_and_drain(&mut session, &stdout_r);
        let f3 = String::from_utf8_lossy(&out3);
        assert!(
            f3.contains("\x1b]9;4;0\x07"),
            "focus switch to a progress-less pane must clear host progress, got {:?}",
            f3
        );

        let out4 = render_and_drain(&mut session, &stdout_r);
        let f4 = String::from_utf8_lossy(&out4);
        assert!(
            !f4.contains("]9;4"),
            "clear is edge-triggered, not level-triggered, got {:?}",
            f4
        );
    }

    #[test]
    fn pointer_shape_mirror_tracks_focus() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) =
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 80, 24, String::new());
        let (r1, _w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p1 = session
            .add_pane(401, r1, Viewport::new(0, 1, 80, 23))
            .unwrap();

        feed(p1, &mut session, b"\x1b]22;crosshair\x1b\\");
        let out1 = render_and_drain(&mut session, &stdout_r);
        let f1 = String::from_utf8_lossy(&out1);
        assert!(
            f1.contains("\x1b]22;crosshair\x1b\\"),
            "shape must be emitted once, got {:?}",
            f1
        );

        let out2 = render_and_drain(&mut session, &stdout_r);
        let f2 = String::from_utf8_lossy(&out2);
        assert!(
            !f2.contains("]22;"),
            "unchanged shape must not re-emit, got {:?}",
            f2
        );

        let (r2, _w2) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let _p2 = session
            .add_pane(402, r2, Viewport::new(0, 1, 80, 23))
            .unwrap();
        let out3 = render_and_drain(&mut session, &stdout_r);
        let f3 = String::from_utf8_lossy(&out3);
        assert!(
            f3.contains("\x1b]22;default\x1b\\"),
            "focus switch to a shape-less pane must restore the default pointer, got {:?}",
            f3
        );
    }

    #[test]
    fn sixel_art_survives_writes_outside_overlay_columns() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) =
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 80, 24, String::new());
        let (r1, _w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p1 = session
            .add_pane(402, r1, Viewport::new(0, 1, 80, 23))
            .unwrap();

        // Draw Sixel at col 10..15, row 3..5 (1-based row 4..5).
        feed(p1, &mut session, b"\x1b[4;11H\x1bP0;1;q\"1;1;40;32#0~\x1b\\");
        let _ = render_and_drain(&mut session, &stdout_r);

        // Update queue text on the SAME rows at col 30 (outside Sixel overlay).
        feed(p1, &mut session, b"\x1b[4;31Hrow1\x1b[5;31Hrow2");
        let out2 = render_and_drain(&mut session, &stdout_r);
        let f2 = String::from_utf8_lossy(&out2);
        assert!(
            !f2.contains("\x1b[4;11H") && !f2.contains("\x1b[5;11H") && !f2.contains("\x1b[5X"),
            "writes outside sixel columns must not erase sixel overlay, got {:?}",
            f2
        );
    }

    #[test]
    fn sixel_in_inactive_split_pane_is_forwarded() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) =
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 80, 24, String::new());
        let (r1, _w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p1 = session
            .add_pane(403, r1, Viewport::new(0, 1, 80, 23))
            .unwrap();
        let (r2, _w2) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let _p2 = session
            .split_active_pane(404, crate::bsp::SplitAxis::Horizontal, r2)
            .unwrap();
        // Focus is now on p2 (bottom pane); p1 (top pane) emits Sixel after resize.
        feed(p1, &mut session, b"\x1b[2;3H\x1bP0;1;q\"1;1;16;16#0~\x1b\\");
        let out = render_and_drain(&mut session, &stdout_r);
        let f = String::from_utf8_lossy(&out);
        assert!(
            f.contains("\x1bP0;1q\"1;1;16;16"),
            "inactive visible split pane must still forward sixel, got {:?}",
            f
        );
    }

    /// Feed a sixel image to `pane_id` and render so the compositor's
    /// host-pixel mirror goes live (overlay armed, `sixel_active` set).
    fn arm_sixel(session: &mut Session, pane_id: u32, stdout_r: &OwnedFd) {
        feed(
            pane_id,
            session,
            b"\x1b[4;11H\x1bP0;1;q\"1;1;40;32#0~\x1b\\",
        );
        let _ = render_and_drain(session, stdout_r);
        assert!(
            session.tabs[0].panes[&pane_id]
                .grid
                .host()
                .sixel_overlay()
                .is_some(),
            "test precondition: overlay must be armed"
        );
        assert!(
            session.compositor.sixel_active(),
            "test precondition: host pixel mirror must be live"
        );
    }

    #[test]
    fn tree_event_detach_and_resize_latch_host_invalidation() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) =
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 80, 24, String::new());
        let (r1, _w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p1 = session
            .add_pane(411, r1, Viewport::new(0, 1, 80, 23))
            .unwrap();
        arm_sixel(&mut session, p1, &stdout_r);

        // A focus change is pixel-irrelevant: it must NOT invalidate.
        session.note_tree_event(TreeEvent::Focused {
            pane_id: p1,
            active: true,
        });
        assert!(
            session.compositor.sixel_active(),
            "focus must not invalidate live pixels"
        );

        // Detach consumes the latch BEFORE the pane is dropped, so the host
        // learns the pixels are stale and the pane-local overlay is gone.
        session.note_tree_event(TreeEvent::Detached { pane_id: p1 });
        assert!(
            !session.compositor.sixel_active(),
            "detach must invalidate host pixels"
        );
        assert!(
            session.tabs[0].panes[&p1]
                .grid
                .host()
                .sixel_overlay()
                .is_none(),
            "detach must drop the stale pane-local overlay"
        );

        // Resize is the same edge: rects no longer map to host cells.
        arm_sixel(&mut session, p1, &stdout_r);
        session.note_tree_event(TreeEvent::Resized { pane_id: p1 });
        assert!(!session.compositor.sixel_active());
        assert!(
            session.tabs[0].panes[&p1]
                .grid
                .host()
                .sixel_overlay()
                .is_none()
        );
    }

    #[test]
    fn closing_a_pane_drops_the_survivors_stale_sixel_overlay() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) =
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 80, 24, String::new());
        let (r1, _w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p1 = session
            .add_pane(412, r1, Viewport::new(0, 1, 80, 23))
            .unwrap();
        let (r2, _w2) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p2 = session
            .split_active_pane(413, SplitAxis::Horizontal, r2)
            .unwrap();
        arm_sixel(&mut session, p1, &stdout_r);

        // Closing p2 collapses the split and resizes p1; p1's pane-local
        // overlay no longer maps to host cells and must be dropped.
        session.close_pane(p2);
        assert!(
            session.tabs[0].panes[&p1]
                .grid
                .host()
                .sixel_overlay()
                .is_none(),
            "surviving pane's overlay must be dropped when the tree resizes it"
        );
    }

    #[test]
    fn stashing_a_pane_drops_the_survivors_stale_sixel_overlay() {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) =
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let mut session = Session::new(event_loop.handle(), stdout_w, 80, 24, String::new());
        let (r1, _w1) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p1 = session
            .add_pane(414, r1, Viewport::new(0, 1, 80, 23))
            .unwrap();
        let (r2, _w2) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let p2 = session
            .split_active_pane(415, SplitAxis::Horizontal, r2)
            .unwrap();
        arm_sixel(&mut session, p1, &stdout_r);

        // p2 is active after the split; stashing it expands p1.
        assert_eq!(session.stash_active_pane().unwrap(), p2);
        assert!(
            session.tabs[0].panes[&p1]
                .grid
                .host()
                .sixel_overlay()
                .is_none(),
            "surviving pane's overlay must be dropped when a stash resizes it"
        );
    }
}
