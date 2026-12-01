use crate::cell::TerminalCell;
use crate::clipboard::make_osc_52_wayland;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyModeState {
    pub cursor_col: usize,
    pub cursor_row: usize,
    pub scroll_offset: usize,
    pub selection_anchor: Option<(usize, usize)>,
    pub search_query: Option<String>,
    pub search_input: Option<String>,
}

impl CopyModeState {
    pub fn new(cursor_col: usize, cursor_row: usize) -> Self {
        Self {
            cursor_col,
            cursor_row,
            scroll_offset: 0,
            selection_anchor: None,
            search_query: None,
            search_input: None,
        }
    }

    pub fn move_up(&mut self, max_history: usize) {
        if self.cursor_row > 0 {
            self.cursor_row -= 1;
        } else if self.scroll_offset < max_history {
            self.scroll_offset += 1;
        }
    }

    pub fn move_down(&mut self, max_row: usize) {
        if self.cursor_row < max_row {
            self.cursor_row += 1;
        } else if self.scroll_offset > 0 {
            self.scroll_offset -= 1;
        }
    }

    pub fn move_left(&mut self) {
        if self.cursor_col > 0 {
            self.cursor_col -= 1;
        }
    }

    pub fn move_right(&mut self, max_col: usize) {
        if self.cursor_col < max_col {
            self.cursor_col += 1;
        }
    }

    pub fn start_selection(&mut self) {
        self.selection_anchor = Some((self.cursor_col, self.cursor_row));
    }

    pub fn clear_selection(&mut self) {
        self.selection_anchor = None;
    }

    pub fn find_match_backward(
        buffer: &crate::ring::Buffer,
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
            let cells = buffer.get_line(line_idx);
            let text = extract_text_from_cells(cells).to_lowercase();
            if text.contains(&query_lower) {
                return Some(line_idx);
            }
        }
        None
    }

    pub fn find_match_forward(
        buffer: &crate::ring::Buffer,
        query: &str,
        start_line: usize,
    ) -> Option<usize> {
        if query.is_empty() {
            return None;
        }
        let head = buffer.head();
        let query_lower = query.to_lowercase();
        for line_idx in (start_line + 1)..head {
            let cells = buffer.get_line(line_idx);
            let text = extract_text_from_cells(cells).to_lowercase();
            if text.contains(&query_lower) {
                return Some(line_idx);
            }
        }
        None
    }
}

pub fn extract_text_from_cells(cells: &[TerminalCell]) -> String {
    let mut s = String::new();
    for cell in cells {
        // Continuation halves of a wide pair carry no content; emitting them
        // as spaces corrupts every CJK/emoji copy (docs/60 deferred item).
        if (cell.flags & crate::cell::FLAG_WIDE_SPACER) != 0 {
            continue;
        }
        if cell.codepoint != 0 && cell.codepoint != 32 {
            if let Some(ch) = char::from_u32(cell.codepoint) {
                s.push(ch);
            }
        } else {
            s.push(' ');
        }
    }
    s.trim_end().to_string()
}

pub fn copy_selection_to_wayland(cells: &[TerminalCell]) -> String {
    let text = extract_text_from_cells(cells);
    make_osc_52_wayland(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_copy_mode_navigation_and_selection() {
        let mut state = CopyModeState::new(5, 10);
        assert_eq!(state.cursor_col, 5);
        assert_eq!(state.cursor_row, 10);

        state.move_up(50);
        assert_eq!(state.cursor_row, 9);

        state.move_down(24);
        assert_eq!(state.cursor_row, 10);

        state.start_selection();
        assert_eq!(state.selection_anchor, Some((5, 10)));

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
        use crate::cell::{FLAG_WIDE_SPACER, pair_closed_cols, pair_start_at};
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
