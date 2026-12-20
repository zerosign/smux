use std::io;
use std::os::fd::{AsRawFd, OwnedFd};

use calloop::{LoopHandle, RegistrationToken};

use crate::input::copy_mode::{BufferPos, CopyModeState, Selection};
use crate::layout::bsp::{CellPx, GridPos, Rect};
use crate::mux::osc_7501::ProgramStatus;
use crate::term::cell::TerminalCell;
use crate::term::ring::Buffer;
use crate::ui::compositor::Viewport;
use crate::vte::{PaneGrid, VteDispatcher};

pub struct PaneSignal {
    pub(crate) token: Option<RegistrationToken>,
    pub(crate) pidfd_token: Option<RegistrationToken>,
}

impl PaneSignal {
    // TODO: we need to implement register for the signal also 
    // pub fn register; 
    
    // unregister signals handler for pane 
    pub fn unregister<'a, S>(&self, handle: &mut LoopHandle<'a, S>) {
        if let Some(token) = self.token {
            let () = handle.remove(token);
        }

        if let Some(token) = self.pidfd_token {
            let () = handle.remove(token);
        }
    }
}

impl Default for PaneSignal {
    fn default() -> PaneSignal {
        Self {
            token: None,
            pidfd_token: None,
        }
    }
}

pub struct Pane {
    pub id: u32,
    pub pty: crate::mux::pty::PtySession,
    pub(crate) signals: PaneSignal,
    buffer: Buffer,
    viewport: Viewport,
    program_status: ProgramStatus,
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
        let buffer = Buffer::new(scrollback_limit, viewport.bound().width as usize)?;
        let pty_raw_fd = pty_master.as_raw_fd();
        let grid = PaneGrid::new(viewport.bound().grid_size(), pty_raw_fd);
        let parser = crate::parser::SmuxParser::new();

        Ok(Self {
            id,
            pty: crate::mux::pty::PtySession::new(child_pid, pty_master),
            signals: Default::default(),
            buffer,
            viewport,
            program_status: ProgramStatus::new(),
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

    pub fn apply_color_scheme(&mut self, scheme: crate::vte::host::ColorScheme) {
        *self.grid.host_mut().color_scheme_mut() = scheme;
        if self.grid.modes().color_scheme_reporting() {
            let _ = rustix::io::write(&self.pty.master, scheme.dsr_notification());
        }
    }

    #[inline]
    #[must_use]
    pub fn bound(&self) -> Rect {
        self.viewport.bound()
    }

    #[inline]
    #[must_use]
    pub const fn size(&self) -> (u16, u16) {
        (self.viewport.bound().width, self.viewport.bound().height)
    }

    #[inline]
    #[must_use]
    pub const fn is_scrolled_back(&self) -> bool {
        self.viewport.scroll_offset() > 0
    }

    #[inline]
    #[must_use]
    pub fn total_lines(&self) -> usize {
        self.buffer.head() + self.grid.height()
    }

    #[must_use]
    pub fn display_process(&self) -> Option<String> {
        self.pty
            .process_name()
            .or_else(|| self.program_status.display_name().map(str::to_owned))
    }

    /// Pane attribution label: non-empty OSC 0/2 title, else child process name,
    /// else `fallback`.
    #[must_use]
    pub fn label(&self, fallback: &str) -> String {
        let title = self.grid.host().title();
        if !title.is_empty() {
            return title.to_string();
        }
        self.pty
            .process_name()
            .unwrap_or_else(|| fallback.to_string())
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
    pub const fn program_status(&self) -> &ProgramStatus {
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
    pub fn mark_damaged(&mut self) {
        self.viewport.mark_damaged();
    }

    #[inline]
    pub fn clear_damage(&mut self) {
        self.viewport.clear_damage();
    }

    #[inline]
    #[must_use]
    pub fn selection(&self) -> Option<Selection> {
        let cm = self.copy_mode.as_ref()?;
        cm.selection(self.abs_line(cm.cursor().row))
    }

    pub(crate) fn scroll_to(&mut self, offset: usize) {
        self.viewport.scroll_to(offset);
        self.mark_damaged();
    }

    pub fn set_cell_px(&mut self, cell_px: CellPx) {
        self.cell_px = cell_px;
        self.grid.set_cell_px(cell_px);
        self.pty.resize(self.bound(), self.cell_px);
    }

    #[inline]
    fn max_scroll(&self) -> usize {
        (self.buffer.head() + self.grid.height())
            .saturating_sub(self.viewport.bound().height as usize)
    }

    fn clamp_scrollback(&mut self) {
        if self.is_scrolled_back() {
            self.viewport.clamp_scroll(self.max_scroll());
        }
    }

    pub fn resize(&mut self, rect: Rect) {
        let prev = self.viewport.bound();
        if prev == rect {
            return;
        }
        self.grid.host_mut().clear_pixels();
        self.viewport.resize(rect);
        if prev.grid_size() == rect.grid_size() {
            return;
        }
        let size = rect.grid_size();
        self.grid.resize(size, &mut self.buffer);
        self.viewport.sync_cursor(self.grid.cursor_pos());
        self.clamp_scrollback();
        if let Some(cm) = &mut self.copy_mode {
            let clamped = size.clamp_pos(cm.cursor());
            *cm.cursor_mut() = clamped;
        }
        self.pty.resize(rect, self.cell_px);
    }

    pub fn scroll_up(&mut self, lines: usize) {
        if self.copy_mode.is_none() {
            let cursor = self.viewport.cursor();
            self.copy_mode = Some(CopyModeState::new(cursor.col, cursor.row));
        }
        let max_scroll = self.max_scroll();
        self.viewport
            .scroll_to((self.viewport.scroll_offset() + lines).min(max_scroll));
        self.viewport.mark_damaged();
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.viewport
            .scroll_to(self.viewport.scroll_offset().saturating_sub(lines));
        if !self.is_scrolled_back()
            && self
                .copy_mode
                .as_ref()
                .is_none_or(|cm| cm.anchor().is_none())
        {
            self.copy_mode = None;
        }
        self.viewport.mark_damaged();
    }

    pub fn exit_scrollback(&mut self) {
        self.viewport.scroll_to(0);
        self.copy_mode = None;
        self.viewport.mark_damaged();
    }

    #[inline]
    #[must_use]
    pub fn abs_line(&self, r: usize) -> usize {
        let head = self.buffer.head();
        let scroll_offset = self.viewport.scroll_offset();
        let vh = self.viewport.bound().height as usize;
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
    pub fn selected_text(&self, sel: Selection) -> String {
        let mut lines = Vec::new();
        for abs_line in sel.start.line..=sel.end.line {
            let row_cells = self.line_cells(abs_line);
            let (col_start, col_end) = sel.col_range(abs_line, row_cells.len()).unwrap_or((0, 0));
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

    /// Starts a mouse drag selection at 1-based screen `(col, row)`.
    pub fn begin_selection(&mut self, col: u16, row: u16) {
        let local = self.bound().screen_1based_to_local(col, row);
        let abs_line = self.abs_line(local.row);
        // Clicks landing on a wide pair's continuation half anchor on the primary (docs/60).
        let local_col = crate::term::cell::pair_start_at(self.line_cells(abs_line), local.col);
        let cm = self
            .copy_mode
            .get_or_insert_with(|| CopyModeState::new(local.col, local.row));
        *cm.cursor_mut() = GridPos::new(local_col, local.row);
        *cm.anchor_mut() = Some(BufferPos::new(local_col, abs_line));
        self.viewport.mark_damaged();
    }

    /// Extends an active mouse drag selection to 1-based screen `(col, row)`,
    /// auto-scrolling when dragging past the top or bottom edge.
    pub fn extend_selection(&mut self, col: u16, row: u16) {
        let pane_rect = self.bound();
        if row <= pane_rect.y + 1 {
            self.scroll_up(1);
        } else if row >= pane_rect.bottom() && self.is_scrolled_back() {
            self.scroll_down(1);
        }

        let local = pane_rect.screen_1based_to_local(col, row);
        let abs_line = self.abs_line(local.row);
        let cm = self
            .copy_mode
            .get_or_insert_with(|| CopyModeState::new(local.col, local.row));
        *cm.cursor_mut() = GridPos::new(local.col, local.row);
        cm.anchor_mut()
            .get_or_insert(BufferPos::new(local.col, abs_line));
        self.viewport.mark_damaged();
    }

    /// Finishes a mouse drag selection, returning the selected text if non-empty.
    pub fn finish_selection(&mut self) -> Option<String> {
        let is_live = !self.is_scrolled_back();
        let copied = self.selection().and_then(|sel| {
            if !sel.is_point() {
                let text = self.selected_text(sel);
                (!text.is_empty()).then_some(text)
            } else {
                if !is_live && let Some(cm) = &mut self.copy_mode {
                    *cm.anchor_mut() = None;
                    self.viewport.mark_damaged();
                }
                None
            }
        });
        if is_live {
            self.copy_mode = None;
            self.viewport.mark_damaged();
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
}
