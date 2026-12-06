use std::collections::HashMap;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};

use calloop::RegistrationToken;

use crate::input::copy_mode::CopyModeState;
use crate::layout::bsp::{BspArena, CellPx, Rect, ResizeDirection, SplitAxis};
use crate::mux::osc_7501::PaneRecordStore;
use crate::term::cell::TerminalCell;
use crate::term::ring::Buffer;
use crate::ui::compositor::{Compositor, Viewport};
use crate::vte::{PaneGrid, VteDispatcher};

pub struct Pane {
    pub id: u32,
    pub pty: crate::mux::pty::PtySession,
    pub token: Option<RegistrationToken>,
    pub pidfd_token: Option<RegistrationToken>,
    pub buffer: Buffer,
    pub viewport: Viewport,
    pub program_status: PaneRecordStore,
    pub copy_mode: Option<CopyModeState>,
    pub grid: PaneGrid,
    pub parser: crate::parser::SmuxParser,
    pub cell_px: CellPx,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Drain {
    Active { bytes: usize, yielded: bool },
    Closed { bytes: usize },
}

impl Pane {
    /// Creates a new [`Pane`] with an allocated scrollback ring buffer and VTE grid.
    ///
    /// # Errors
    /// Returns an `io::Error` if allocating the `memfd`-backed scrollback [`Buffer`] fails.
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
            pty: crate::mux::pty::PtySession::new(child_pid, pty_master),
            token: None,
            pidfd_token: None,
            buffer,
            viewport,
            program_status: PaneRecordStore::new(),
            copy_mode: None,
            grid,
            parser,
            cell_px: CellPx::DEFAULT,
        })
    }

    fn sync_foreground_child(&mut self) {
        if self
            .pty
            .child_exited(self.grid.has_foreground_child_state())
        {
            self.grid.on_child_exit(&mut self.viewport);
        }
    }

    #[inline]
    pub fn notify_focus(&self, focused: bool) {
        if self.grid.modes().focus_reporting() {
            let seq: &[u8] = if focused { b"\x1b[I" } else { b"\x1b[O" };
            let _ = rustix::io::write(&self.pty.master, seq);
        }
    }

    #[inline]
    #[must_use]
    pub fn rect(&self) -> Rect {
        self.viewport.rect()
    }

    pub fn set_cell_px(&mut self, cell_px: CellPx) {
        self.cell_px = cell_px;
        self.grid.set_cell_px(cell_px);
        self.pty.resize(self.rect(), self.cell_px);
    }

    pub fn apply_rect(&mut self, rect: Rect) {
        self.viewport.set_rect(rect);
        self.grid.resize(rect.grid_size(), &mut self.buffer);
        self.pty.resize(rect, self.cell_px);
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
                .is_none_or(|cm| cm.selection_anchor.is_none())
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

    #[inline]
    #[must_use]
    pub fn abs_line(&self, r: usize) -> usize {
        let head = self.buffer.head();
        let scroll_offset = self.viewport.scroll_offset;
        let vh = self.viewport.height as usize;
        let total_lines = head + self.grid.height();
        let start_line = total_lines.saturating_sub(vh + scroll_offset);
        start_line + r
    }

    #[inline]
    #[must_use]
    pub fn line_cells(&self, abs_line: usize) -> &[TerminalCell] {
        let head = self.buffer.head();
        if abs_line < head {
            self.buffer.line(abs_line)
        } else {
            let grid_row = abs_line - head;
            if grid_row < self.grid.height() {
                self.grid.row_cells(grid_row)
            } else {
                &[]
            }
        }
    }

    #[must_use]
    pub fn selected_text(&self, start: (usize, usize), end: (usize, usize)) -> String {
        let (p1, p2) = crate::layout::geom::order_grid_points(start, end);

        let mut lines = Vec::new();
        for abs_line in p1.1..=p2.1 {
            let row_cells = self.line_cells(abs_line);
            let col_start = if abs_line == p1.1 { p1.0 } else { 0 };
            let col_end = if abs_line == p2.1 {
                (p2.0 + 1).min(row_cells.len())
            } else {
                row_cells.len()
            };
            // Whole-pair selection: a range ending on a wide primary would
            // otherwise yank half a glyph (docs/60 deferred item, resolved).
            let (col_start, col_end) =
                crate::term::cell::pair_closed_cols(row_cells, col_start, col_end);

            if col_start < col_end && col_start < row_cells.len() {
                let slice = &row_cells[col_start..col_end];
                lines.push(crate::input::copy_mode::extract_text_from_cells(slice));
            } else {
                lines.push(String::new());
            }
        }
        lines.join("\n")
    }

    #[must_use]
    pub fn selected_cells(
        &self,
        start: (usize, usize),
        end: (usize, usize),
    ) -> Vec<TerminalCell> {
        let (p1, p2) = crate::layout::geom::order_grid_points(start, end);

        let mut res = Vec::new();
        for abs_line in p1.1..=p2.1 {
            let row_cells = self.line_cells(abs_line);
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

    /// Starts a mouse drag selection at 1-based screen `(col, row)`.
    pub fn begin_selection(&mut self, col: u16, row: u16) {
        let local = self.rect().screen_1based_to_local(col, row);
        let abs_line = self.abs_line(local.row);
        // Clicks landing on a wide pair's continuation half anchor on the primary (docs/60).
        let local_col = crate::term::cell::pair_start_at(self.line_cells(abs_line), local.col);
        let cm = self
            .copy_mode
            .get_or_insert_with(|| CopyModeState::new(local.col, local.row));
        cm.cursor_col = local_col;
        cm.cursor_row = local.row;
        cm.selection_anchor = Some((local_col, abs_line));
        self.viewport.damage.mark_all(self.viewport.height as usize);
    }

    /// Extends an active mouse drag selection to 1-based screen `(col, row)`,
    /// auto-scrolling when dragging past the top or bottom edge.
    pub fn extend_selection(&mut self, col: u16, row: u16) {
        let pane_rect = self.rect();
        if row <= pane_rect.y + 1 {
            self.scroll_up(1);
        } else if row >= pane_rect.bottom() && self.viewport.scroll_offset > 0 {
            self.scroll_down(1);
        }

        let local = pane_rect.screen_1based_to_local(col, row);
        let abs_line = self.abs_line(local.row);
        let cm = self
            .copy_mode
            .get_or_insert_with(|| CopyModeState::new(local.col, local.row));
        cm.cursor_col = local.col;
        cm.cursor_row = local.row;
        if cm.selection_anchor.is_none() {
            cm.selection_anchor = Some((local.col, abs_line));
        }
        self.viewport.damage.mark_all(self.viewport.height as usize);
    }

    /// Finishes a mouse drag selection, returning the selected text if non-empty.
    pub fn finish_selection(&mut self) -> Option<String> {
        let is_live = self.viewport.scroll_offset == 0;
        let cur_row = self.copy_mode.as_ref().map_or(0, |cm| cm.cursor_row);
        let cur_abs_line = self.abs_line(cur_row);
        let selection = self.copy_mode.as_ref().and_then(|cm| {
            cm.selection_anchor
                .map(|anchor| (anchor, (cm.cursor_col, cur_abs_line)))
        });

        let mut copied = None;
        if let Some((anchor, target)) = selection {
            if anchor != target {
                let text = self.selected_text(anchor, target);
                if !text.is_empty() {
                    copied = Some(text);
                }
            } else if !is_live && let Some(cm) = &mut self.copy_mode {
                cm.selection_anchor = None;
                self.viewport.damage.mark_all(self.viewport.height as usize);
            }
        }
        if is_live {
            self.copy_mode = None;
            self.viewport.damage.mark_all(self.viewport.height as usize);
        }
        copied
    }

    /// Drains up to `max_reads` chunks from `self.pty` using the reusable `read_buf`.
    pub(crate) fn drain(&mut self, read_buf: &mut [u8], max_reads: usize) -> Drain {
        let mut total = 0;
        let mut closed = false;
        let mut reads = 0;

        while reads < max_reads {
            match self.pty.read(read_buf) {
                Ok(n) if n > 0 => {
                    reads += 1;
                    total += n;
                    let slice = &read_buf[..n];

                    let mut dispatcher = VteDispatcher {
                        grid: &mut self.grid,
                        scrollback: &mut self.buffer,
                        viewport: &mut self.viewport,
                        status_store: &mut self.program_status,
                    };

                    self.parser.advance(&mut dispatcher, slice);
                }
                // EAGAIN is "nothing right now" — the pane stays live. EOF
                // (`Ok(0)`), EIO (slave closed) and any other error mean the
                // stream is over, so they share one exit instead of three arms
                // that had to be kept in sync by hand.
                Err(rustix::io::Errno::AGAIN) => break,
                Ok(_) | Err(_) => {
                    closed = true;
                    break;
                }
            }
        }

        if closed {
            Drain::Closed { bytes: total }
        } else {
            if total > 0 {
                self.sync_foreground_child();
            }
            Drain::Active {
                bytes: total,
                yielded: reads == max_reads,
            }
        }
    }

    pub(crate) fn highlight_selection(
        &self,
        clipped: Rect,
        compositor: &mut Compositor,
        bg: u32,
        fg: u32,
    ) {
        let Some(ref cm) = self.copy_mode else {
            return;
        };
        let Some(anchor) = cm.selection_anchor else {
            return;
        };
        let target = (cm.cursor_col, self.abs_line(cm.cursor_row));
        let (p1, p2) = crate::layout::geom::order_grid_points(anchor, target);
        let x0 = clipped.x as usize;
        let w = clipped.width as usize;
        let inner_h = clipped.height as usize;
        for r in 0..inner_h {
            let r_abs_line = self.abs_line(r);
            if r_abs_line < p1.1 || r_abs_line > p2.1 {
                continue;
            }
            let c_start = if r_abs_line == p1.1 { p1.0 } else { 0 };
            let c_end = if r_abs_line == p2.1 {
                (p2.0 + 1).min(w)
            } else {
                w
            };
            let (c_start, c_end) = {
                let cells = self.line_cells(r_abs_line);
                let (s, e) = crate::term::cell::pair_closed_cols(cells, c_start, c_end);
                (s.min(w), e.min(w))
            };
            if c_start >= c_end || c_start >= w {
                continue;
            }
            let screen_r = clipped.y as usize + r;
            compositor.highlight_span(screen_r, x0 + c_start..x0 + c_end, bg, fg);
        }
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
    #[must_use]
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
            let rect = pane.rect();
            pane.apply_rect(rect);
        }
    }

    pub fn resize_pane(&mut self, dir: ResizeDirection, delta: u16) -> bool {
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

/// Owns the tab tree, active selection, monotonic ID allocators, stashed panes,
/// and child-PID lookup table.
pub struct Workspace {
    pub tabs: Vec<Tab>,
    pub active_tab_idx: usize,
    /// Monotonic tab id allocator (id 1 is the initial tab).
    pub next_tab_id: u32,
    pub next_pane_id: u32,
    /// Session-wide pool of stashed / parked background panes.
    pub stashed: HashMap<u32, StashedPane>,
    /// Maps child process PID -> pane ID for SIGCHLD-based exit detection.
    pub pid_to_pane: HashMap<u32, u32>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

impl Workspace {
    #[must_use]
    pub fn new() -> Self {
        Self {
            tabs: vec![Tab::new(1, "#1".to_string())],
            active_tab_idx: 0,
            next_tab_id: 2,
            next_pane_id: 1,
            stashed: HashMap::new(),
            pid_to_pane: HashMap::new(),
        }
    }

    pub fn alloc_tab_id(&mut self) -> u32 {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        id
    }

    pub fn alloc_pane_id(&mut self) -> u32 {
        let id = self.next_pane_id;
        self.next_pane_id += 1;
        id
    }

    #[inline]
    #[must_use]
    pub fn active_tab(&self) -> &Tab {
        &self.tabs[self.active_tab_idx]
    }

    #[inline]
    pub fn active_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active_tab_idx]
    }

    #[must_use]
    pub fn active_pane(&self) -> Option<&Pane> {
        let tab = self.active_tab();
        tab.panes.get(&tab.active_pane_id)
    }

    pub fn active_pane_mut(&mut self) -> Option<&mut Pane> {
        let tab = self.active_tab_mut();
        let active_id = tab.active_pane_id;
        tab.panes.get_mut(&active_id)
    }

    /// Looks up a live or stashed pane by id.
    #[must_use]
    pub fn pane(&self, pane_id: u32) -> Option<&Pane> {
        self.tabs
            .iter()
            .find_map(|t| t.panes.get(&pane_id))
            .or_else(|| self.stashed.get(&pane_id).map(|s| &s.pane))
    }

    /// Mutably looks up a live or stashed pane by id.
    pub fn pane_mut(&mut self, pane_id: u32) -> Option<&mut Pane> {
        self.tabs
            .iter_mut()
            .find_map(|t| t.panes.get_mut(&pane_id))
            .or_else(|| self.stashed.get_mut(&pane_id).map(|s| &mut s.pane))
    }

    /// Returns the index of the tab that owns `pane_id`, if any.
    #[must_use]
    pub fn locate_pane(&self, pane_id: u32) -> Option<usize> {
        self.tabs
            .iter()
            .position(|tab| tab.panes.contains_key(&pane_id))
    }

    /// Returns `true` when every tab has zero panes.
    #[must_use]
    pub fn all_empty(&self) -> bool {
        self.tabs.iter().all(|tab| tab.panes.is_empty())
    }

    #[must_use]
    pub fn next_tab_idx(&self) -> usize {
        (self.active_tab_idx + 1) % self.tabs.len()
    }

    #[must_use]
    pub fn prev_tab_idx(&self) -> usize {
        if self.active_tab_idx == 0 {
            self.tabs.len().saturating_sub(1)
        } else {
            self.active_tab_idx - 1
        }
    }

    #[must_use]
    pub fn active_pane_size(&self) -> (u16, u16) {
        self.active_pane()
            .map_or((80, 24), |p| (p.viewport.width, p.viewport.height))
    }

    #[must_use]
    pub fn active_pane_cwd(&self) -> Option<std::path::PathBuf> {
        let pane = self.active_pane()?;
        if let Some(cwd) = pane.grid.host().cwd()
            && cwd.is_dir()
        {
            return Some(cwd.clone());
        }
        if pane.pty.pid > 0
            && let Ok(link) = std::fs::read_link(format!("/proc/{}/cwd", pane.pty.pid))
            && link.is_dir()
        {
            return Some(link);
        }
        None
    }

    pub fn focus_direction(&mut self, dir_x: i32, dir_y: i32) -> Option<(u32, u32)> {
        let active_tab = self.active_tab_mut();
        if active_tab.panes.len() <= 1 {
            return None;
        }
        let cur_id = active_tab.active_pane_id;
        let cur_rect = active_tab.panes.get(&cur_id).map(Pane::rect)?;

        let mut best_id = None;
        let mut min_cost = i64::MAX;

        for (&pane_id, pane) in &active_tab.panes {
            if pane_id == cur_id {
                continue;
            }
            if let Some(c) = cur_rect.directional_focus_cost(pane.rect(), dir_x, dir_y)
                && c < min_cost
            {
                min_cost = c;
                best_id = Some(pane_id);
            }
        }

        let id = best_id?;
        let prev_id = active_tab.active_pane_id;
        active_tab.zoomed_pane = None;
        active_tab.active_pane_id = id;
        Some((prev_id, id))
    }
}
