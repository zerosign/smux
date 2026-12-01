use std::collections::HashMap;

use crate::bsp::GridPos;
use crate::cell::{FLAG_GRAPHEME, FLAG_HYPERLINK, FLAG_UL_COLOR, TerminalCell};

/// Lazy state for `Mode 2027` grapheme clustering (only allocated when Mode 2027 is active).
#[derive(Default)]
struct GraphemeState {
    pool: Vec<String>,
    /// Anchor of the last written cluster cell. `row` is a PHYSICAL row
    /// (`row_map`-resolved), because anchors must survive scroll rotation.
    last_cell_pos: Option<GridPos>,
    pending_zwj: bool,
}

/// Sparse sidecar storage for `SGR 58`, `OSC 8` hyperlinks, and `Mode 2027` grapheme clusters.
#[derive(Default)]
pub struct CellExtras {
    ul_color: u32,
    ul_colors: HashMap<(usize, usize), u32>,
    hyperlinks: Vec<String>,
    active_hyperlink: Option<u16>,
    hyperlink_cells: HashMap<(usize, usize), u16>,
    graphemes: Option<Box<GraphemeState>>,
}

impl CellExtras {
    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.ul_colors.is_empty()
            && self.hyperlink_cells.is_empty()
            && self.graphemes.as_ref().map_or(true, |g| g.pool.is_empty())
    }

    #[inline(always)]
    pub fn grapheme_pool(&self) -> &[String] {
        self.graphemes.as_deref().map_or(&[], |g| g.pool.as_slice())
    }

    #[inline(always)]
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

    #[inline(always)]
    pub(super) fn set_ul_color(&mut self, color: u32) {
        self.ul_color = color;
    }

    #[inline(always)]
    pub(super) fn has_cell_maps(&self) -> bool {
        !self.ul_colors.is_empty() || !self.hyperlink_cells.is_empty()
    }

    pub(super) fn set_hyperlink(&mut self, uri: &str) {
        if uri.is_empty() {
            self.active_hyperlink = None;
        } else if let Some(idx) = self.hyperlinks.iter().position(|u| u == uri) {
            self.active_hyperlink = Some(idx as u16);
        } else if self.hyperlinks.len() < u16::MAX as usize {
            let idx = self.hyperlinks.len() as u16;
            self.hyperlinks.push(uri.to_string());
            self.active_hyperlink = Some(idx);
        }
    }

    #[inline(always)]
    pub(super) fn note_grapheme_anchor(&mut self, phys_r: usize, col: usize) {
        let g = self.graphemes.get_or_insert_with(Default::default);
        g.last_cell_pos = Some(GridPos::new(col, phys_r));
        g.pending_zwj = false;
    }

    /// Physical-row anchor of the clusterable cell, if any (owned state lookup;
    /// adjacency interpretation against the live cursor is `PaneGrid`'s job).
    #[inline(always)]
    pub(super) fn anchor_pos(&self) -> Option<GridPos> {
        self.graphemes.as_ref().and_then(|g| g.last_cell_pos)
    }

    #[inline(always)]
    pub(super) fn clear_pending_zwj(&mut self) {
        if let Some(ref mut g) = self.graphemes {
            g.pending_zwj = false;
        }
    }

    #[inline(always)]
    pub(super) fn has_pending_zwj(&self) -> bool {
        self.graphemes.as_ref().is_some_and(|g| g.pending_zwj)
    }

    pub(super) fn try_append_grapheme(
        &mut self,
        cells: &mut [TerminalCell],
        width: usize,
        c: char,
    ) -> bool {
        let Some(anchor) = self.graphemes.as_ref().and_then(|g| g.last_cell_pos) else {
            return false;
        };
        let idx = anchor.row * width + anchor.col;
        let Some(existing) = cells.get_mut(idx) else {
            return false;
        };
        let g = self.graphemes.get_or_insert_with(Default::default);
        if (existing.flags & FLAG_GRAPHEME) != 0 {
            if let Some(s) = g.pool.get_mut(existing.codepoint as usize) {
                s.push(c);
            }
        } else if let Some(base_ch) = char::from_u32(existing.codepoint) {
            let mut cluster = String::with_capacity(8);
            cluster.push(base_ch);
            cluster.push(c);
            let pool_id = g.pool.len() as u32;
            g.pool.push(cluster);
            existing.codepoint = pool_id;
            existing.flags |= FLAG_GRAPHEME;
        }
        g.pending_zwj = c == '\u{200D}';
        true
    }

    pub(super) fn collect_visible<'a>(
        &'a self,
        row_map: &[usize],
        rect: crate::bsp::Rect,
        screen_ul: &mut HashMap<(usize, usize), u32>,
        screen_links: &mut HashMap<(usize, usize), &'a str>,
    ) {
        let inner_x = rect.x as usize;
        let inner_y = rect.y as usize;
        let inner_w = rect.width as usize;
        let inner_h = rect.height as usize;
        for (&(phys_r, c), &ul) in &self.ul_colors {
            if c >= inner_w {
                continue;
            }
            let Some(vis_r) = row_map.iter().position(|&pr| pr == phys_r) else {
                continue;
            };
            if vis_r < inner_h {
                screen_ul.insert((inner_y + vis_r, inner_x + c), ul);
            }
        }
        for (&(phys_r, c), &link_id) in &self.hyperlink_cells {
            if c >= inner_w {
                continue;
            }
            let Some(vis_r) = row_map.iter().position(|&pr| pr == phys_r) else {
                continue;
            };
            if vis_r >= inner_h {
                continue;
            }
            if let Some(url) = self.hyperlinks.get(link_id as usize) {
                screen_links.insert((inner_y + vis_r, inner_x + c), url.as_str());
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

    #[inline(always)]
    pub fn clear_row(&mut self, phys_r: usize) {
        if !self.ul_colors.is_empty() {
            self.ul_colors.retain(|&(r, _), _| r != phys_r);
        }
        if !self.hyperlink_cells.is_empty() {
            self.hyperlink_cells.retain(|&(r, _), _| r != phys_r);
        }
    }

    #[inline(always)]
    pub fn record_cell(&mut self, phys_r: usize, col: usize) {
        if self.ul_color != 0 {
            self.ul_colors.insert((phys_r, col), self.ul_color);
        } else if !self.ul_colors.is_empty() {
            self.ul_colors.remove(&(phys_r, col));
        }
        if let Some(id) = self.active_hyperlink {
            self.hyperlink_cells.insert((phys_r, col), id);
        } else if !self.hyperlink_cells.is_empty() {
            self.hyperlink_cells.remove(&(phys_r, col));
        }
    }

    pub(super) fn shift_rows_up(&mut self, delta: usize) {
        if delta == 0 {
            return;
        }
        if !self.ul_colors.is_empty() {
            self.ul_colors = self
                .ul_colors
                .drain()
                .filter_map(|((r, c), v)| r.checked_sub(delta).map(|nr| ((nr, c), v)))
                .collect();
        }
        if !self.hyperlink_cells.is_empty() {
            self.hyperlink_cells = self
                .hyperlink_cells
                .drain()
                .filter_map(|((r, c), v)| r.checked_sub(delta).map(|nr| ((nr, c), v)))
                .collect();
        }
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
