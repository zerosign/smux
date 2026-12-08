use crate::input::clipboard::osc_52;
use crate::layout::bsp::GridPos;
use crate::mux::session::Pane;
use crate::term::cell::TerminalCell;

/// Absolute position in a pane's combined scrollback + live grid buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BufferPos {
    pub col: usize,
    pub line: usize,
}

impl BufferPos {
    #[inline]
    #[must_use]
    pub const fn new(col: usize, line: usize) -> Self {
        Self { col, line }
    }
}

/// Ordered inclusive selection span `[start..=end]` in buffer coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub start: BufferPos,
    pub end: BufferPos,
}

impl Selection {
    #[inline]
    #[must_use]
    pub const fn new(a: BufferPos, b: BufferPos) -> Self {
        let (p1, p2) = crate::layout::geom::order_grid_points((a.col, a.line), (b.col, b.line));
        Self {
            start: BufferPos::new(p1.0, p1.1),
            end: BufferPos::new(p2.0, p2.1),
        }
    }

    #[inline]
    #[must_use]
    pub const fn is_point(self) -> bool {
        self.start.col == self.end.col && self.start.line == self.end.line
    }

    /// Half-open `[col_start..col_end)` range on `line`, clamped to `width`.
    #[inline]
    #[must_use]
    pub fn col_range(self, line: usize, width: usize) -> Option<(usize, usize)> {
        if line < self.start.line || line > self.end.line {
            return None;
        }
        let col_start = if line == self.start.line {
            self.start.col
        } else {
            0
        };
        let col_end = if line == self.end.line {
            (self.end.col + 1).min(width)
        } else {
            width
        };
        Some((col_start, col_end))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyModeState {
    cursor: GridPos,
    anchor: Option<BufferPos>,
    search_query: Option<String>,
    search_input: Option<String>,
}

impl CopyModeState {
    #[must_use]
    pub const fn new(cursor_col: usize, cursor_row: usize) -> Self {
        Self {
            cursor: GridPos::new(cursor_col, cursor_row),
            anchor: None,
            search_query: None,
            search_input: None,
        }
    }

    #[inline]
    #[must_use]
    pub const fn cursor(&self) -> GridPos {
        self.cursor
    }

    #[inline]
    pub fn cursor_mut(&mut self) -> &mut GridPos {
        &mut self.cursor
    }

    #[inline]
    pub fn set_cursor(&mut self, pos: GridPos) {
        self.cursor = pos;
    }

    #[inline]
    #[must_use]
    pub const fn anchor(&self) -> Option<BufferPos> {
        self.anchor
    }

    #[inline]
    pub fn set_anchor(&mut self, pos: BufferPos) {
        self.anchor = Some(pos);
    }

    #[inline]
    pub fn ensure_anchor(&mut self, pos: BufferPos) {
        if self.anchor.is_none() {
            self.anchor = Some(pos);
        }
    }

    #[inline]
    pub fn clear_anchor(&mut self) {
        self.anchor = None;
    }

    #[inline]
    #[must_use]
    pub const fn selection(&self, cursor_abs_line: usize) -> Option<Selection> {
        let Some(anchor) = self.anchor else {
            return None;
        };
        Some(Selection::new(
            anchor,
            BufferPos::new(self.cursor.col, cursor_abs_line),
        ))
    }

    #[inline]
    #[must_use]
    pub fn search_input(&self) -> Option<&str> {
        self.search_input.as_deref()
    }

    pub fn move_up(&mut self) {
        if self.cursor.row > 0 {
            self.cursor.row -= 1;
        }
    }

    pub fn move_down(&mut self, max_row: usize) {
        if self.cursor.row < max_row {
            self.cursor.row += 1;
        }
    }

    pub fn move_left(&mut self) {
        if self.cursor.col > 0 {
            self.cursor.col -= 1;
        }
    }

    pub fn move_right(&mut self, max_col: usize) {
        if self.cursor.col < max_col {
            self.cursor.col += 1;
        }
    }

    #[must_use]
    pub fn find_match_backward(
        buffer: &crate::term::ring::Buffer,
        query: &str,
        start_line: usize,
    ) -> Option<usize> {
        if query.is_empty() || start_line == 0 {
            return None;
        }
        let head = buffer.head();
        let query_lower = query.to_lowercase();
        let max_search = start_line.min(head);
        for line_idx in (0..max_search).rev() {
            let cells = buffer.line(line_idx);
            let text = extract_text_from_cells(cells).to_lowercase();
            if text.contains(&query_lower) {
                return Some(line_idx);
            }
        }
        None
    }

    #[must_use]
    pub fn find_match_forward(
        buffer: &crate::term::ring::Buffer,
        query: &str,
        start_line: usize,
    ) -> Option<usize> {
        if query.is_empty() {
            return None;
        }
        let head = buffer.head();
        let query_lower = query.to_lowercase();
        for line_idx in (start_line + 1)..head {
            let cells = buffer.line(line_idx);
            let text = extract_text_from_cells(cells).to_lowercase();
            if text.contains(&query_lower) {
                return Some(line_idx);
            }
        }
        None
    }
}

#[must_use]
pub fn extract_text_from_cells(cells: &[TerminalCell]) -> String {
    let mut s = String::new();
    for cell in cells {
        // Continuation halves of a wide pair carry no content; emitting them
        // as spaces corrupts every CJK/emoji copy (docs/60 deferred item).
        if cell.is_wide_spacer() {
            continue;
        }
        if cell.is_blank() {
            s.push(' ');
        } else if let crate::term::cell::CellContent::Char(ch) = cell.content() {
            s.push(ch);
        }
    }
    s.trim_end().to_string()
}

#[must_use]
pub fn copy_selection_to_wayland(cells: &[TerminalCell]) -> String {
    let text = extract_text_from_cells(cells);
    osc_52(&text)
}

/// Outcome of routing one stdin chunk into a pane that is viewing
/// scrollback (docs/65: the copy-mode keymap now lives with the feature;
/// `main.rs` applies only Session-level effects).
#[derive(Debug, PartialEq, Eq)]
pub enum CopyInput {
    /// Chunk contained nothing actionable.
    Nothing,
    /// Something scrolled/changed; repaint requested.
    Render,
    /// Scrollback was left (`exit_scrollback` already performed).
    Exit,
    /// Selection yanked (already copied internally): caller must place text
    /// on the clipboard, and repaint.
    CopyAndExit(String),
}

impl Pane {
    /// Search-then-jump used by the prompt, `n`, and `N` (the arithmetic was
    /// triplicated in the old inline handler).
    fn seek_match(&mut self, query: &str, backward: bool) -> bool {
        let head = self.buffer().head();
        let vh = self.viewport().height as usize;
        let cur_start = head.saturating_sub(vh + self.viewport().scroll_offset);
        let found = if backward {
            CopyModeState::find_match_backward(self.buffer(), query, cur_start)
        } else {
            CopyModeState::find_match_forward(self.buffer(), query, cur_start)
        };
        if let Some(line) = found {
            let max_scroll = head.saturating_sub(vh);
            let new_offset = head.saturating_sub(line + vh).min(max_scroll);
            self.scroll_to(new_offset);
            return true;
        }
        false
    }

    /// Route one stdin chunk while this pane is in scrollback / copy mode.
    fn route_search_input(&mut self, bytes: &[u8]) -> Option<CopyInput> {
        match bytes {
            b"\r" | b"\n" => {
                let query = self
                    .copy_mode_mut()
                    .and_then(|cm| cm.search_input.take())
                    .unwrap_or_default();
                if !query.is_empty() {
                    self.seek_match(&query, true);
                    if let Some(cm) = self.copy_mode_mut() {
                        cm.search_query = Some(query); // set even on no-match, as before
                    }
                }
                Some(CopyInput::Render)
            }
            b"\x1b" => {
                if let Some(cm) = self.copy_mode_mut() {
                    cm.search_input = None;
                }
                Some(CopyInput::Render)
            }
            b"\x08" | b"\x7f" => {
                if let Some(cm) = self.copy_mode_mut()
                    && let Some(ref mut input) = cm.search_input
                {
                    input.pop();
                }
                Some(CopyInput::Render)
            }
            _ => {
                if bytes.iter().any(|b| *b < 0x20 || *b == 0x7f) {
                    return Some(CopyInput::Render);
                }
                if let Ok(s) = std::str::from_utf8(bytes) {
                    if let Some(cm) = self.copy_mode_mut()
                        && let Some(ref mut input) = cm.search_input
                    {
                        input.push_str(s);
                    }
                    return Some(CopyInput::Render);
                }
                // Invalid UTF-8 fragment: fall through to navigation
                None
            }
        }
    }

    pub fn route_copy_input(&mut self, bytes: &[u8]) -> CopyInput {
        // 1. Search prompt: printable bytes build the query; control
        //    sequences are swallowed (never injected raw into the prompt).
        if self
            .copy_mode()
            .is_some_and(|cm| cm.search_input.is_some())
            && let Some(action) = self.route_search_input(bytes)
        {
            return action;
        }

        // 2. Multi-byte navigation.
        match bytes {
            b"\x1b[A" => {
                self.scroll_up(1);
                return CopyInput::Render;
            }
            b"\x1b[B" => {
                self.scroll_down(1);
                return CopyInput::Render;
            }
            b"\x1b[5~" => {
                self.scroll_up((self.viewport().height as usize / 2).max(1));
                return CopyInput::Render;
            }
            b"\x1b[6~" => {
                self.scroll_down((self.viewport().height as usize / 2).max(1));
                return CopyInput::Render;
            }
            _ => {}
        }

        // 3. Single-key vim-ish navigation & selection.
        let mut rendered = false;
        for &byte in bytes {
            match byte {
                // `q`/Esc end the review; `G` (to the live bottom) has no
                // other view to reach, so all three leave copy-mode.
                b'q' | 0x1b | b'G' => {
                    self.exit_scrollback();
                    return CopyInput::Exit;
                }
                b'k' => {
                    self.scroll_up(1);
                    rendered = true;
                }
                b'j' => {
                    self.scroll_down(1);
                    rendered = true;
                }
                0x15 | b'u' => {
                    self.scroll_up((self.viewport().height as usize / 2).max(1));
                    rendered = true;
                }
                0x04 | b'd' => {
                    self.scroll_down((self.viewport().height as usize / 2).max(1));
                    rendered = true;
                }
                b'g' => {
                    self.scroll_up(100_000);
                    rendered = true;
                }

                b'v' | b' ' => {
                    if let Some(cm) = self.copy_mode() {
                        if cm.anchor().is_some() {
                            if let Some(cm) = self.copy_mode_mut() {
                                cm.clear_anchor();
                            }
                        } else {
                            let cursor = cm.cursor();
                            let abs_line = self.abs_line(cursor.row);
                            if let Some(cm) = self.copy_mode_mut() {
                                cm.set_anchor(BufferPos::new(cursor.col, abs_line));
                            }
                        }
                        rendered = true;
                    }
                }
                b'/' => {
                    if let Some(cm) = self.copy_mode_mut() {
                        cm.search_input = Some(String::new());
                        rendered = true;
                    }
                }
                b'n' | b'N' => {
                    let backward = byte == b'n';
                    let query = self
                        .copy_mode()
                        .and_then(|cm| cm.search_query.clone());
                    if let Some(q) = query
                        && self.seek_match(&q, backward)
                    {
                        rendered = true;
                    }
                }
                b'y' | b'\r' | b'\n' => {
                    let text = self
                        .selection()
                        .map(|sel| self.selected_text(sel))
                        .unwrap_or_default();
                    self.exit_scrollback();
                    if text.is_empty() {
                        return CopyInput::Exit;
                    }
                    return CopyInput::CopyAndExit(text);
                }
                _ => {}
            }
        }
        if rendered {
            CopyInput::Render
        } else {
            CopyInput::Nothing
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_copy_mode_navigation_and_selection() {
        let mut state = CopyModeState::new(5, 10);
        assert_eq!(state.cursor(), GridPos::new(5, 10));

        state.move_up();
        assert_eq!(state.cursor().row, 9);

        state.move_down(24);
        assert_eq!(state.cursor().row, 10);

        state.set_anchor(BufferPos::new(5, 10));
        assert_eq!(state.anchor(), Some(BufferPos::new(5, 10)));
        assert_eq!(
            state.selection(10),
            Some(Selection::new(BufferPos::new(5, 10), BufferPos::new(5, 10)))
        );

        let mut cells = vec![TerminalCell::default(); 10];
        let hello = "test";
        for (i, ch) in hello.chars().enumerate() {
            cells[i].codepoint = ch as u32;
        }
        let osc = copy_selection_to_wayland(&cells);
        assert_eq!(osc, "\x1b]52;c;dGVzdA==\x1b\\");
    }

    #[test]
    fn test_wide_pair_text_extraction_and_ranges() {
        use crate::term::cell::{FLAG_WIDE_SPACER, pair_closed_cols, pair_start_at};
        let mut cells = vec![TerminalCell::default(); 6];
        cells[0].codepoint = 'a' as u32;
        cells[0].width = 1;
        cells[1].codepoint = 0x6F22;
        cells[1].width = 2;
        cells[2].flags = FLAG_WIDE_SPACER;
        cells[2].width = 0;
        cells[3].codepoint = 'b' as u32;
        cells[3].width = 1;

        // Spacers must not leak as spaces (old behavior: "a漢 b").
        assert_eq!(extract_text_from_cells(&cells[..4]), "a\u{6F22}b");

        assert_eq!(pair_start_at(&cells, 2), 1, "spacer anchors to primary");
        assert_eq!(pair_start_at(&cells, 3), 3, "normal cell unchanged");
        assert_eq!(pair_closed_cols(&cells, 2, 4), (1, 4), "left cut closes");
        assert_eq!(pair_closed_cols(&cells, 1, 2), (1, 3), "right cut closes");
        assert_eq!(pair_closed_cols(&cells, 0, 1), (0, 1), "no pair untouched");
    }
}
