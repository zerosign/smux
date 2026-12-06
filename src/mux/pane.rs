use std::io;
use std::os::fd::{AsRawFd, OwnedFd};

use calloop::RegistrationToken;

use crate::input::copy_mode::CopyModeState;
use crate::layout::bsp::{CellPx, Rect};
use crate::mux::osc_7501::PaneRecordStore;
use crate::term::cell::TerminalCell;
use crate::term::ring::Buffer;
use crate::ui::compositor::{Compositor, Viewport};
use crate::vte::{PaneGrid, VteDispatcher};

pub struct Pane {
    pub id: u32,
    pub pty: crate::mux::pty::PtySession,
    pub(crate) token: Option<RegistrationToken>,
    pub(crate) pidfd_token: Option<RegistrationToken>,
    buffer: Buffer,
    viewport: Viewport,
    program_status: PaneRecordStore,
    copy_mode: Option<CopyModeState>,
    pub grid: PaneGrid,
    parser: crate::parser::SmuxParser,
    cell_px: CellPx,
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

    #[inline]
    #[must_use]
    pub const fn size(&self) -> (u16, u16) {
        (self.viewport.width, self.viewport.height)
    }

    #[inline]
    #[must_use]
    pub const fn is_scrolled_back(&self) -> bool {
        self.viewport.scroll_offset > 0
    }

    #[inline]
    #[must_use]
    pub fn total_lines(&self) -> usize {
        self.buffer.head() + self.grid.height()
    }

    #[must_use]
    pub fn display_process(&self) -> Option<String> {
        self.pty.process_name().or_else(|| {
            self.program_status
                .root
                .as_ref()
                .and_then(|r| r.app.clone().or_else(|| r.title.clone()))
        })
    }

    #[inline]
    #[must_use]
    pub const fn viewport(&self) -> &Viewport {
        &self.viewport
    }

    #[inline]
    #[must_use]
    pub const fn buffer(&self) -> &Buffer {
        &self.buffer
    }

    #[cfg(test)]
    pub fn buffer_mut(&mut self) -> &mut Buffer {
        &mut self.buffer
    }

    #[cfg(test)]
    pub fn feed_vte(&mut self, bytes: &[u8]) {
        let mut dispatcher = VteDispatcher {
            grid: &mut self.grid,
            scrollback: &mut self.buffer,
            viewport: &mut self.viewport,
            status_store: &mut self.program_status,
        };
        self.parser.advance(&mut dispatcher, bytes);
    }

    #[inline]
    #[must_use]
    pub const fn program_status(&self) -> &PaneRecordStore {
        &self.program_status
    }

    #[inline]
    #[must_use]
    pub const fn copy_mode(&self) -> Option<&CopyModeState> {
        self.copy_mode.as_ref()
    }

    #[inline]
    pub(crate) fn copy_mode_mut(&mut self) -> Option<&mut CopyModeState> {
        self.copy_mode.as_mut()
    }

    #[inline]
    pub fn set_rect(&mut self, rect: Rect) {
        self.viewport.set_rect(rect);
    }

    #[inline]
    pub fn mark_damaged(&mut self) {
        self.viewport.damage.mark_all(self.viewport.height as usize);
    }

    #[inline]
    pub fn clear_damage(&mut self) {
        self.viewport.damage.clear();
    }

    pub(crate) fn scroll_to(&mut self, offset: usize) {
        self.viewport.scroll_offset = offset;
        if let Some(cm) = &mut self.copy_mode {
            cm.scroll_offset = offset;
        }
        self.mark_damaged();
    }

    pub fn set_cell_px(&mut self, cell_px: CellPx) {
        self.cell_px = cell_px;
        self.grid.set_cell_px(cell_px);
        self.pty.resize(self.rect(), self.cell_px);
    }

    pub fn resize(&mut self, rect: Rect) {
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
