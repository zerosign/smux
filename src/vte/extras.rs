use std::collections::HashMap;

/// Lazy state for `Mode 2027` grapheme clustering (only allocated when Mode 2027 is active).
#[derive(Default)]
pub(super) struct GraphemeState {
    pub(super) pool: Vec<String>,
    pub(super) last_cell_pos: Option<(usize, usize)>,
    pub(super) pending_zwj: bool,
}

/// Sparse sidecar storage for `SGR 58`, `OSC 8` hyperlinks, and `Mode 2027` grapheme clusters.
#[derive(Default)]
pub struct CellExtras {
    pub(super) ul_color: u32,
    pub(super) ul_colors: HashMap<(usize, usize), u32>,
    pub(super) hyperlinks: Vec<String>,
    pub(super) active_hyperlink: Option<u16>,
    pub(super) hyperlink_cells: HashMap<(usize, usize), u16>,
    pub(super) graphemes: Option<Box<GraphemeState>>,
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
    pub(super) fn graphemes_mut(&mut self) -> &mut GraphemeState {
        self.graphemes.get_or_insert_with(Default::default)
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
