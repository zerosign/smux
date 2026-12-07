use crate::layout::bsp::{BspArena, GridSize, Rect, SplitAxis};
use crate::term::cell::TerminalCell;
use crate::term::damage::DamageTracker;
use crate::layout::geom::{cells, param_count};

#[derive(Debug, Clone)]
pub struct Viewport {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub scroll_offset: usize,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub damage: DamageTracker,
}

impl Viewport {
    #[must_use]
    pub fn new(x: u16, y: u16, width: u16, height: u16) -> Self {
        let mut damage = DamageTracker::new();
        damage.mark_all(height as usize);
        Self {
            x,
            y,
            width,
            height,
            scroll_offset: 0,
            cursor_col: 0,
            cursor_row: 0,
            damage,
        }
    }

    #[inline]
    #[must_use]
    pub fn rect(&self) -> Rect {
        Rect::new(self.x, self.y, self.width.max(1), self.height.max(1))
    }

    #[inline]
    pub fn set_rect(&mut self, rect: Rect) {
        self.x = rect.x;
        self.y = rect.y;
        self.width = rect.width;
        self.height = rect.height;
        self.damage.mark_all(rect.height as usize);
    }

    #[inline]
    pub fn sync_cursor(&mut self, pos: crate::layout::bsp::GridPos) {
        self.cursor_col = cells(pos.col);
        self.cursor_row = cells(pos.row);
    }
}

impl crate::vte::VteViewport for Viewport {
    #[inline]
    fn mark_row(&mut self, row: usize) {
        self.damage.mark_row(row);
    }

    #[inline]
    fn mark_range(&mut self, rows: std::ops::RangeInclusive<usize>) {
        self.damage.mark_range(rows);
    }

    #[inline]
    fn mark_all(&mut self, rows: usize) {
        self.damage.mark_all(rows);
    }

    #[inline]
    fn sync_cursor(&mut self, pos: crate::layout::bsp::GridPos) {
        Viewport::sync_cursor(self, pos);
    }
}

pub struct Compositor {
    pub front: Vec<TerminalCell>,
    pub back: Vec<TerminalCell>,
    pub cols: usize,
    pub rows: usize,
    pub damage: DamageTracker,
    sixel_active: bool,
}

impl Compositor {
    #[must_use]
    pub fn new(cols: usize, rows: usize) -> Self {
        let size = cols * rows;
        let mut damage = DamageTracker::new();
        damage.mark_all(rows);

        Self {
            front: vec![TerminalCell::default(); size],
            back: vec![TerminalCell::SENTINEL; size],
            cols,
            rows,
            damage,
            sixel_active: false,
        }
    }

    #[inline]
    pub fn mark_sixel_active(&mut self) {
        self.sixel_active = true;
    }

    /// Whether the host may still show pixels forwarded since the last
    /// invalidation (docs/63 host mirror).
    #[inline]
    #[must_use]
    pub fn sixel_active(&self) -> bool {
        self.sixel_active
    }

    /// Invalidates the outer-terminal backing buffer if Sixel pixels are active,
    /// forcing blank cells to overwrite leftover Sixel graphics on the next diff.
    #[inline]
    pub fn invalidate_sixel(&mut self) {
        if self.sixel_active {
            self.back.fill(TerminalCell::SENTINEL);
            self.sixel_active = false;
        }
    }

    /// Surgical sibling of `invalidate_sixel` (docs/63): marks one screen rect
    /// as "host content unknown" so the next diff re-emits those cells even if
    /// the grid thinks they are unchanged — how forwarded Sixel pixels get
    /// deleted when an app overwrites the area with the same blanks it had
    /// before the image was drawn.
    pub fn force_reemit(&mut self, rect: Rect) {
        let last_row = rect.bottom().min(cells(self.rows));
        for r in (rect.y as usize).min(self.rows)..last_row as usize {
            let row = &mut self.back[r * self.cols..(r + 1) * self.cols];
            let c0 = (rect.x as usize).min(self.cols);
            let c1 = (rect.right() as usize).min(self.cols);
            if c0 < c1 {
                row[c0..c1].fill(TerminalCell::SENTINEL);
            }
        }
    }

    #[inline]
    #[must_use]
    pub const fn size(&self) -> GridSize {
        GridSize::new(self.cols, self.rows)
    }

    #[inline]
    #[must_use]
    pub fn front_row(&self, row: usize) -> &[TerminalCell] {
        let start = row * self.cols;
        &self.front[start..start + self.cols]
    }

    #[inline]
    pub fn front_row_mut(&mut self, row: usize) -> &mut [TerminalCell] {
        let start = row * self.cols;
        &mut self.front[start..start + self.cols]
    }

    #[inline]
    #[must_use]
    pub fn back_row(&self, row: usize) -> &[TerminalCell] {
        let start = row * self.cols;
        &self.back[start..start + self.cols]
    }

    #[inline]
    pub fn back_row_mut(&mut self, row: usize) -> &mut [TerminalCell] {
        let start = row * self.cols;
        &mut self.back[start..start + self.cols]
    }

    /// Copies one pane-grid row into `clipped` at `row_offset`, padding the
    /// remainder with blanks and guarding against clipped wide primaries.
    #[inline]
    pub fn blit_row(&mut self, clipped: Rect, row_offset: usize, src_cells: &[TerminalCell]) {
        let screen_r = clipped.y as usize + row_offset;
        if screen_r >= clipped.bottom() as usize {
            return;
        }
        let x0 = clipped.x as usize;
        let avail = clipped.width as usize;
        let n = src_cells.len().min(avail);
        let front_row = self.front_row_mut(screen_r);
        front_row[x0..x0 + n].copy_from_slice(&src_cells[..n]);
        if n > 0 && front_row[x0 + n - 1].width == 2 {
            front_row[x0 + n - 1] = TerminalCell::default();
        }
        if n < avail {
            front_row[x0 + n..x0 + avail].fill(TerminalCell::default());
        }
        self.damage.mark_row(screen_r);
    }

    /// Applies reverse-video selection colors to `cols` on `screen_r`.
    #[inline]
    pub fn highlight_span(
        &mut self,
        screen_r: usize,
        cols: std::ops::Range<usize>,
        bg: u32,
        fg: u32,
    ) {
        let front_row = self.front_row_mut(screen_r);
        for cell in &mut front_row[cols] {
            cell.attr |= crate::term::pen::attr::REVERSE;
            cell.bg_color = bg;
            cell.fg_color = fg;
        }
        self.damage.mark_row(screen_r);
    }

    pub fn draw_split_dividers(
        &mut self,
        bsp: &BspArena,
        active_pane_id: u32,
        theme: &crate::ui::theme::Theme,
    ) {
        let screen = Rect::new(0, 0, cells(self.cols), cells(self.rows));
        bsp.for_each_divider(active_pane_id, |div| {
            let clipped = div.rect.clip(screen);
            let fg = if div.is_active {
                theme.border_active
            } else {
                theme.border_inactive
            };
            let glyph = match div.axis {
                SplitAxis::Vertical => '│',
                SplitAxis::Horizontal => '─',
            };
            let cell = TerminalCell::new(glyph, fg, crate::term::pen::color::DEFAULT_BG);
            for r in clipped.y as usize..clipped.bottom() as usize {
                let c0 = clipped.x as usize;
                let c1 = clipped.right() as usize;
                self.front_row_mut(r)[c0..c1].fill(cell);
                self.damage.mark_row(r);
            }
        });
    }
}

/// Zero-overhead static-dispatch interface for UI widgets rendered onto the compositor.
pub trait Widget {
    fn bounds(&self) -> Rect;
    fn draw(&mut self, compositor: &mut Compositor, theme: &crate::ui::theme::Theme);
}

/// Clipped horizontal cell cursor for writing styled spans inside a single compositor row.
pub struct RowCursor<'a> {
    row: &'a mut [TerminalCell],
    col: usize,
    end_col: usize,
}

impl<'a> RowCursor<'a> {
    #[inline]
    pub fn new(row: &'a mut [TerminalCell], span: crate::layout::geom::ColSpan) -> Self {
        let span = span.clamp_to(row.len());
        Self {
            row,
            col: span.start,
            end_col: span.end,
        }
    }

    #[inline]
    pub fn write_str(&mut self, text: &str, fg: u32, bg: u32, bold: bool) {
        for ch in text.chars() {
            // Display cells, not chars: a wide glyph claims its spacer column
            // here, exactly like the VTE grid does, so the compositor's column
            // model and the host terminal's agree. A width-0 (combining) char
            // is kept at one cell — labels are not grapheme-cluster renderers.
            let cells = crate::term::cell::char_cells(ch).max(1);
            if self.col + cells > self.end_col {
                break;
            }
            let mut cell = TerminalCell::new(ch, fg, bg);
            if bold {
                cell.attr = crate::term::pen::attr::BOLD;
            }
            cell.width = param_count(cells);
            self.row[self.col] = cell;
            if cells == 2 {
                self.row[self.col + 1] = TerminalCell::spacer_for(&cell);
            }
            self.col += cells;
        }
    }

    #[inline]
    pub fn fill(&mut self, bg: u32) {
        let white = crate::term::pen::color::rgb(255, 255, 255);
        while self.col < self.end_col {
            self.row[self.col] = TerminalCell::new(' ', white, bg);
            self.col += 1;
        }
    }
}
