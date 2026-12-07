use std::collections::HashMap;

use crate::layout::bsp::GridPos;
use crate::term::cell::{CellContent, FLAG_HYPERLINK, FLAG_UL_COLOR, TerminalCell};
use crate::layout::geom::{cells, count};

const ZERO_WIDTH_JOINER: char = '\u{200D}';

/// Clustering anchor state for `Mode 2027` (`row` is a physical `row_map`
/// row so anchors survive scroll rotation). Eliminates the invalid
/// `(last_cell_pos: None, pending_zwj: true)` state.
#[derive(Default, Clone, Copy)]
enum ClusterAnchor {
    #[default]
    Idle,
    Ready(GridPos),
    /// Anchor ended with [`ZERO_WIDTH_JOINER`]; the next printable char joins this cluster.
    Pending(GridPos),
}

impl ClusterAnchor {
    #[inline]
    const fn pos(self) -> Option<GridPos> {
        match self {
            Self::Idle => None,
            Self::Ready(pos) | Self::Pending(pos) => Some(pos),
        }
    }
}

/// Lazy state for `Mode 2027` grapheme clustering (only allocated when Mode 2027 is active).
#[derive(Default)]
struct GraphemeState {
    pool: Vec<String>,
    anchor: ClusterAnchor,
}

impl GraphemeState {
    fn append_to_cell(&mut self, cell: &mut TerminalCell, anchor: GridPos, c: char) {
        match cell.content() {
            CellContent::GraphemePoolId(id) => {
                if let Some(s) = self.pool.get_mut(id) {
                    s.push(c);
                }
            }
            CellContent::Char(base_ch) => {
                let mut cluster = String::with_capacity(8);
                cluster.push(base_ch);
                cluster.push(c);
                let pool_id = count(self.pool.len());
                self.pool.push(cluster);
                cell.set_grapheme_pool_id(pool_id);
            }
            CellContent::Empty => {}
        }
        self.anchor = if c == ZERO_WIDTH_JOINER {
            ClusterAnchor::Pending(anchor)
        } else {
            ClusterAnchor::Ready(anchor)
        };
    }
}

#[inline]
fn visible_screen_pos(
    row_map: &[usize],
    rect: crate::layout::bsp::Rect,
    phys_r: usize,
    col: usize,
) -> Option<(usize, usize)> {
    if col >= rect.width as usize {
        return None;
    }
    let vis_r = row_map.iter().position(|&pr| pr == phys_r)?;
    (vis_r < rect.height as usize).then_some((rect.y as usize + vis_r, rect.x as usize + col))
}

/// Per-physical-row sparse map for rare per-cell metadata (`SGR 58`, `OSC 8`).
/// Avoids screen-wide `SipHash` and `HashMap::retain` scans on row clears/writes.
struct RowCellMap<V: Copy> {
    rows: Vec<Vec<(u16, V)>>,
    len: usize,
}

impl<V: Copy> Default for RowCellMap<V> {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            len: 0,
        }
    }
}

impl<V: Copy> RowCellMap<V> {
    #[inline]
    const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    fn has_row(&self, phys_r: usize) -> bool {
        self.len != 0 && self.rows.get(phys_r).is_some_and(|r| !r.is_empty())
    }

    #[inline]
    fn set(&mut self, phys_r: usize, col: usize, val: V) {
        let Ok(col_u16) = u16::try_from(col) else {
            return;
        };
        if phys_r >= self.rows.len() {
            self.rows.resize_with(phys_r + 1, Vec::new);
        }
        let row = &mut self.rows[phys_r];
        if let Some((_, existing)) = row.iter_mut().find(|(c, _)| *c == col_u16) {
            *existing = val;
        } else {
            row.push((col_u16, val));
            self.len += 1;
        }
    }

    #[inline]
    fn remove(&mut self, phys_r: usize, col: usize) {
        if self.len == 0 {
            return;
        }
        let Ok(col_u16) = u16::try_from(col) else {
            return;
        };
        let Some(row) = self.rows.get_mut(phys_r) else {
            return;
        };
        if let Some(pos) = row.iter().position(|(c, _)| *c == col_u16) {
            row.swap_remove(pos);
            self.len -= 1;
        }
    }

    #[inline]
    fn sync(&mut self, phys_r: usize, col: usize, val: Option<V>) {
        match val {
            Some(v) => self.set(phys_r, col, v),
            None => self.remove(phys_r, col),
        }
    }

    #[inline]
    fn clear_row(&mut self, phys_r: usize) {
        let Some(row) = self.rows.get_mut(phys_r) else {
            return;
        };
        if !row.is_empty() {
            self.len -= row.len();
            row.clear();
        }
    }

    #[inline]
    fn clear_range(&mut self, phys_r: usize, range: std::ops::Range<usize>) {
        let Some(row) = self.rows.get_mut(phys_r) else {
            return;
        };
        if row.is_empty() {
            return;
        }
        let before = row.len();
        row.retain(|&(c, _)| !range.contains(&(c as usize)));
        self.len -= before - row.len();
    }

    fn shift_up(&mut self, delta: usize) {
        if delta == 0 || self.len == 0 {
            return;
        }
        let drop = delta.min(self.rows.len());
        for row in self.rows.drain(..drop) {
            self.len -= row.len();
        }
    }

    fn clear(&mut self) {
        self.rows.clear();
        self.len = 0;
    }

    fn iter_all(&self) -> impl Iterator<Item = (usize, usize, V)> + '_ {
        self.rows
            .iter()
            .enumerate()
            .flat_map(|(r, entries)| entries.iter().map(move |&(c, v)| (r, c as usize, v)))
    }
}

/// Sparse sidecar storage for `SGR 58`, `OSC 8` hyperlinks, and `Mode 2027` grapheme clusters.
#[derive(Default)]
pub struct CellExtras {
    ul_color: u32,
    ul_colors: RowCellMap<u32>,
    hyperlinks: Vec<String>,
    active_hyperlink: Option<u16>,
    hyperlink_cells: RowCellMap<u16>,
    graphemes: Option<Box<GraphemeState>>,
}

impl CellExtras {
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ul_colors.is_empty()
            && self.hyperlink_cells.is_empty()
            && self.graphemes.as_ref().is_none_or(|g| g.pool.is_empty())
    }

    #[inline]
    #[must_use]
    pub fn grapheme_pool(&self) -> &[String] {
        self.graphemes.as_deref().map_or(&[], |g| g.pool.as_slice())
    }

    #[inline]
    pub(super) fn pen_flags(&self) -> u8 {
        let mut flags = 0u8;
        if self.ul_color != 0 {
            flags |= FLAG_UL_COLOR;
        }
        if self.active_hyperlink.is_some() {
            flags |= FLAG_HYPERLINK;
        }
        flags
    }

    #[inline]
    pub(super) fn set_ul_color(&mut self, color: u32) {
        self.ul_color = color;
    }

    #[inline]
    pub(super) fn needs_cell_sync(&self, phys_r: usize) -> bool {
        self.ul_color != 0
            || self.active_hyperlink.is_some()
            || self.ul_colors.has_row(phys_r)
            || self.hyperlink_cells.has_row(phys_r)
    }

    pub(super) fn set_hyperlink(&mut self, uri: &str) {
        self.active_hyperlink = (!uri.is_empty())
            .then(|| self.intern_hyperlink(uri))
            .flatten();
    }

    fn intern_hyperlink(&mut self, uri: &str) -> Option<u16> {
        if let Some(idx) = self.hyperlinks.iter().position(|u| u == uri) {
            return Some(cells(idx));
        }
        if self.hyperlinks.len() >= u16::MAX as usize {
            return None;
        }
        let idx = cells(self.hyperlinks.len());
        self.hyperlinks.push(uri.to_string());
        Some(idx)
    }

    #[inline]
    pub(super) fn note_grapheme_anchor(&mut self, phys_r: usize, col: usize) {
        let g = self.graphemes.get_or_insert_with(Default::default);
        g.anchor = ClusterAnchor::Ready(GridPos::new(col, phys_r));
    }

    /// Physical-row anchor of the clusterable cell, if any (owned state lookup;
    /// adjacency interpretation against the live cursor is `PaneGrid`'s job).
    #[inline]
    pub(super) fn anchor_pos(&self) -> Option<GridPos> {
        self.graphemes.as_ref().and_then(|g| g.anchor.pos())
    }

    #[inline]
    pub(super) fn clear_pending_zwj(&mut self) {
        if let Some(ref mut g) = self.graphemes
            && let ClusterAnchor::Pending(pos) = g.anchor
        {
            g.anchor = ClusterAnchor::Ready(pos);
        }
    }

    #[inline]
    pub(super) fn has_pending_zwj(&self) -> bool {
        self.graphemes
            .as_ref()
            .is_some_and(|g| matches!(g.anchor, ClusterAnchor::Pending(_)))
    }

    pub(super) fn try_append_grapheme(
        &mut self,
        cells: &mut [TerminalCell],
        width: usize,
        c: char,
    ) -> bool {
        let Some(ref mut g) = self.graphemes else {
            return false;
        };
        let Some(anchor) = g.anchor.pos() else {
            return false;
        };
        let Some(existing) = cells.get_mut(anchor.row * width + anchor.col) else {
            return false;
        };
        g.append_to_cell(existing, anchor, c);
        true
    }

    pub(super) fn collect_visible<'a>(
        &'a self,
        row_map: &[usize],
        rect: crate::layout::bsp::Rect,
        screen_ul: &mut HashMap<(usize, usize), u32>,
        screen_links: &mut HashMap<(usize, usize), &'a str>,
    ) {
        for (phys_r, c, ul) in self.ul_colors.iter_all() {
            if let Some(pos) = visible_screen_pos(row_map, rect, phys_r, c) {
                screen_ul.insert(pos, ul);
            }
        }
        for (phys_r, c, link_id) in self.hyperlink_cells.iter_all() {
            if let Some(pos) = visible_screen_pos(row_map, rect, phys_r, c)
                && let Some(url) = self.hyperlinks.get(link_id as usize)
            {
                screen_links.insert(pos, url.as_str());
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn ul_color(&self) -> u32 {
        self.ul_color
    }
    #[cfg(test)]
    pub(crate) fn active_hyperlink(&self) -> Option<u16> {
        self.active_hyperlink
    }
    #[cfg(test)]
    pub(crate) fn hyperlinks(&self) -> &[String] {
        &self.hyperlinks
    }

    #[inline]
    pub fn clear_row(&mut self, phys_r: usize) {
        self.ul_colors.clear_row(phys_r);
        self.hyperlink_cells.clear_row(phys_r);
    }

    #[inline]
    pub fn clear_row_range(&mut self, phys_r: usize, range: std::ops::Range<usize>) {
        self.ul_colors.clear_range(phys_r, range.clone());
        self.hyperlink_cells.clear_range(phys_r, range);
    }

    #[inline]
    pub fn record_cell(&mut self, phys_r: usize, col: usize) {
        let ul = (self.ul_color != 0).then_some(self.ul_color);
        self.ul_colors.sync(phys_r, col, ul);
        self.hyperlink_cells.sync(phys_r, col, self.active_hyperlink);
    }

    pub(super) fn shift_rows_up(&mut self, delta: usize) {
        self.ul_colors.shift_up(delta);
        self.hyperlink_cells.shift_up(delta);
    }

    pub fn clear_screen_cells(&mut self) {
        self.ul_colors.clear();
        self.hyperlink_cells.clear();
    }

    pub fn clear_all(&mut self) {
        self.ul_color = 0;
        self.ul_colors.clear();
        self.hyperlinks.clear();
        self.active_hyperlink = None;
        self.hyperlink_cells.clear();
        self.graphemes = None;
    }
}
