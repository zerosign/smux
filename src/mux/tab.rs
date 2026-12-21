use std::collections::HashMap;
use std::io;

use crate::layout::bsp::{BspArena, CellPx, Rect, ResizeDirection, SplitAxis, SplitRatio};
use crate::mux::pane::Pane;

pub struct StashedPane {
    pub(crate) pane: Pane,
    #[cfg_attr(not(feature = "ipc"), allow(dead_code))]
    pub(crate) origin_tab_id: u32,
    pub(crate) origin_axis: Option<SplitAxis>,
    pub(crate) stashed_at: std::time::Instant,
}

pub enum FocusMatch {
    Pane { pane_id: u32, tab_id: u32, tab_idx: usize },
    Tab { tab_id: u32, tab_idx: usize },
    Process { pane_id: u32, tab_id: u32, tab_idx: usize, process: String },
}

pub struct Tab {
    pub(crate) id: u32,
    pub(crate) title: String,
    panes: HashMap<u32, Pane>,
    active_pane_id: u32,
    bsp_arena: BspArena,
    zoomed_pane: Option<u32>,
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

    #[inline]
    #[must_use]
    pub const fn active_pane_id(&self) -> u32 {
        self.active_pane_id
    }

    #[inline]
    #[must_use]
    pub const fn zoomed_pane(&self) -> Option<u32> {
        self.zoomed_pane
    }

    #[inline]
    #[must_use]
    pub const fn is_zoomed(&self) -> bool {
        self.zoomed_pane.is_some()
    }

    #[inline]
    #[must_use]
    pub const fn bsp_arena(&self) -> &BspArena {
        &self.bsp_arena
    }

    #[inline]
    #[must_use]
    pub const fn panes(&self) -> &HashMap<u32, Pane> {
        &self.panes
    }

    #[inline]
    #[must_use]
    pub fn pane(&self, id: u32) -> Option<&Pane> {
        self.panes.get(&id)
    }

    #[inline]
    pub fn pane_mut(&mut self, id: u32) -> Option<&mut Pane> {
        self.panes.get_mut(&id)
    }

    #[inline]
    #[must_use]
    pub fn active_pane(&self) -> Option<&Pane> {
        self.panes.get(&self.active_pane_id)
    }

    #[inline]
    pub fn active_pane_mut(&mut self) -> Option<&mut Pane> {
        self.panes.get_mut(&self.active_pane_id)
    }

    #[inline]
    #[must_use]
    pub fn pane_count(&self) -> usize {
        self.panes.len()
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.panes.is_empty()
    }

    #[inline]
    #[must_use]
    pub fn contains_pane(&self, id: u32) -> bool {
        self.panes.contains_key(&id)
    }

    #[inline]
    pub fn panes_mut(&mut self) -> std::collections::hash_map::IterMut<'_, u32, Pane> {
        self.panes.iter_mut()
    }

    #[inline]
    pub fn visible_panes(&self) -> impl Iterator<Item = (u32, &Pane)> {
        let zoomed_id = self.zoomed_pane;
        self.panes
            .iter()
            .filter(move |&(&id, _)| zoomed_id.is_none_or(|z| z == id))
            .map(|(&id, pane)| (id, pane))
    }

    #[inline]
    pub fn visible_panes_mut(&mut self) -> impl Iterator<Item = (u32, &mut Pane)> {
        let zoomed_id = self.zoomed_pane;
        self.panes
            .iter_mut()
            .filter(move |&(&id, _)| zoomed_id.is_none_or(|z| z == id))
            .map(|(&id, pane)| (id, pane))
    }

    #[inline]
    #[must_use]
    pub fn into_panes(self) -> HashMap<u32, Pane> {
        self.panes
    }

    #[must_use]
    pub fn find_divider_at(&self, col: u16, row: u16) -> Option<(usize, SplitAxis, Rect)> {
        self.bsp_arena.find_divider_at(col, row)
    }

    pub fn sync_pane_bounds(&mut self) {
        for (pane_id, rect) in self.bsp_arena.collect_leaf_rects() {
            if let Some(pane) = self.panes.get_mut(&pane_id) {
                pane.resize(rect);
            }
        }
    }

    pub fn place_initial_pane(&mut self, mut pane: Pane, bounds: Rect) {
        let pane_id = pane.id;
        pane.resize(bounds);
        self.bsp_arena = BspArena::new(pane_id, bounds);
        self.active_pane_id = pane_id;
        self.panes.insert(pane_id, pane);
    }

    pub fn insert_pane(&mut self, pane: Pane, rect: Rect) -> bool {
        let pane_id = pane.id;
        if self.bsp_arena.is_empty() {
            self.bsp_arena = BspArena::new(pane_id, rect);
        }
        self.panes.insert(pane_id, pane);
        self.active_pane_id = pane_id;
        if self.panes.len() > 1 {
            self.sync_pane_bounds();
            true
        } else {
            false
        }
    }

    /// Splits the active pane in BSP tree, returning the new pane's rect.
    ///
    /// # Errors
    /// Returns an `io::Error` if BSP splitting fails.
    pub fn split(&mut self, new_pane_id: u32, axis: SplitAxis) -> io::Result<Rect> {
        let (_r1, r2) = self
            .bsp_arena
            .split(self.active_pane_id, new_pane_id, axis, SplitRatio::HALF)
            .map_err(io::Error::other)?;
        Ok(r2)
    }

    pub fn insert_split(&mut self, pane: Pane) {
        let new_pane_id = pane.id;
        self.panes.insert(new_pane_id, pane);
        self.active_pane_id = new_pane_id;
        self.zoomed_pane = None;
        self.sync_pane_bounds();
    }

    pub fn remove_pane(&mut self, pane_id: u32) -> (Option<Pane>, u32, bool) {
        let removed = self.panes.remove(&pane_id);
        self.zoomed_pane = None;
        self.active_pane_id = self
            .bsp_arena
            .remove(pane_id)
            .or_else(|| self.panes.keys().next().copied())
            .unwrap_or(0);
        let next_active = self.active_pane_id;
        self.sync_pane_bounds();
        let tab_empty = self.panes.is_empty();
        (removed, next_active, tab_empty)
    }

    /// Removes `pane_id` for stashing, returning `(pane, origin_axis)`.
    pub fn stash_remove_pane(&mut self, pane_id: u32) -> Option<(Pane, Option<SplitAxis>)> {
        let origin_axis = self.bsp_arena.parent_split_axis(pane_id);
        let pane = self.panes.remove(&pane_id)?;
        self.zoomed_pane = None;
        self.active_pane_id = self
            .bsp_arena
            .remove(pane_id)
            .or_else(|| self.panes.keys().next().copied())
            .unwrap_or(0);
        self.sync_pane_bounds();
        Some((pane, origin_axis))
    }

    /// Attempts to restore `pane` as a split of the active pane; returns `Some(pane)`
    /// unchanged if the remaining space is too small to split.
    pub fn restore_split_pane(&mut self, pane: Pane, axis: SplitAxis) -> Option<Pane> {
        let pane_id = pane.id;
        if self
            .bsp_arena
            .split(self.active_pane_id, pane_id, axis, SplitRatio::HALF)
            .is_ok()
        {
            self.active_pane_id = pane_id;
            self.panes.insert(pane_id, pane);
            self.sync_pane_bounds();
            None
        } else {
            Some(pane)
        }
    }

    pub fn resize_pane(&mut self, dir: ResizeDirection, delta: u16) -> bool {
        if self.panes.len() <= 1 || self.is_zoomed() {
            return false;
        }
        if self.bsp_arena.resize_leaf(self.active_pane_id, dir, delta) {
            self.sync_pane_bounds();
            true
        } else {
            false
        }
    }

    pub fn resize_all(&mut self, bounds: Rect) {
        self.bsp_arena.compute_layout(bounds);
        if let Some(active_id) = self.zoomed_pane {
            if let Some(pane) = self.panes.get_mut(&active_id) {
                pane.resize(bounds);
            }
        } else {
            self.sync_pane_bounds();
        }
    }

    pub fn resize_split(&mut self, node_id: usize, ratio: SplitRatio) {
        self.bsp_arena.resize_split(node_id, ratio);
        self.sync_pane_bounds();
    }

    /// Clears zoom if active and restores all panes to their BSP layout.
    pub fn unzoom(&mut self) -> bool {
        if self.zoomed_pane.take().is_some() {
            self.sync_pane_bounds();
            true
        } else {
            false
        }
    }

    pub fn toggle_zoom(&mut self, bounds: Rect) -> bool {
        if self.panes.len() <= 1 {
            return false;
        }
        if !self.unzoom() {
            let active_id = self.active_pane_id;
            self.zoomed_pane = Some(active_id);
            if let Some(pane) = self.panes.get_mut(&active_id) {
                pane.resize(bounds);
            }
        }
        true
    }

    pub fn clear_zoom(&mut self) {
        self.zoomed_pane = None;
    }

    pub fn focus_pane(&mut self, pane_id: u32) -> Option<u32> {
        if self.active_pane_id == pane_id || !self.panes.contains_key(&pane_id) {
            return None;
        }
        let prev_id = self.active_pane_id;
        self.unzoom();
        self.active_pane_id = pane_id;
        Some(prev_id)
    }

    pub fn focus_pane_if_present(&mut self, pane_id: u32) {
        if self.panes.contains_key(&pane_id) {
            self.active_pane_id = pane_id;
        }
    }

    pub fn focus_pane_by_process(&mut self, query: &str) -> Option<(u32, String)> {
        let (pane_id, process) = self.panes.iter().find_map(|(&p_id, pane)| {
            pane.display_process()
                .filter(|name| name.eq_ignore_ascii_case(query))
                .map(|name| (p_id, name))
        })?;
        self.focus_pane_if_present(pane_id);
        Some((pane_id, process))
    }

    pub fn focus_direction(&mut self, dir_x: i32, dir_y: i32) -> Option<(u32, u32)> {
        if self.panes.len() <= 1 {
            return None;
        }
        let cur_id = self.active_pane_id;
        let cur_rect = self.panes.get(&cur_id).map(Pane::bound)?;

        let id = self
            .panes
            .iter()
            .filter(|&(&pane_id, _)| pane_id != cur_id)
            .filter_map(|(&pane_id, pane)| {
                cur_rect
                    .directional_focus_cost(pane.bound(), dir_x, dir_y)
                    .map(|cost| (cost, pane_id))
            })
            .min_by_key(|&(cost, _)| cost)
            .map(|(_, pane_id)| pane_id)?;
        let prev_id = self.active_pane_id;
        self.unzoom();
        self.active_pane_id = id;
        Some((prev_id, id))
    }

    pub fn focus_next(&mut self) -> Option<(u32, u32)> {
        if self.panes.len() <= 1 {
            return None;
        }
        let mut pane_ids: Vec<u32> = self.panes.keys().copied().collect();
        pane_ids.sort_unstable();
        let pos = pane_ids
            .iter()
            .position(|&id| id == self.active_pane_id)?;
        let prev_id = self.active_pane_id;
        let next_id = pane_ids[(pos + 1) % pane_ids.len()];
        self.unzoom();
        self.active_pane_id = next_id;
        Some((prev_id, next_id))
    }

    /// Toggles the active split axis between Horizontal and Vertical.
    ///
    /// # Errors
    /// Returns an error string if there is no active pane or [`BspArena::toggle_split_axis`] fails.
    pub fn flip_split(&mut self) -> Result<SplitAxis, String> {
        if self.active_pane_id == 0 {
            return Err("No active pane".to_string());
        }
        let new_axis = self
            .bsp_arena
            .toggle_split_axis(self.active_pane_id)
            .map_err(|e| e.to_string())?;
        self.zoomed_pane = None;
        self.sync_pane_bounds();
        Ok(new_axis)
    }

    /// Swaps the active pane with its immediate sibling in the split tree.
    ///
    /// # Errors
    /// Returns an error string if there is no active pane or [`BspArena::swap_sibling`] fails.
    pub fn swap_pane(&mut self) -> Result<u32, String> {
        if self.active_pane_id == 0 {
            return Err("No active pane".to_string());
        }
        self.bsp_arena
            .swap_sibling(self.active_pane_id)
            .map_err(|e| e.to_string())?;
        self.zoomed_pane = None;
        self.sync_pane_bounds();
        Ok(self.active_pane_id)
    }

    pub fn set_cell_px(&mut self, cell_px: CellPx) {
        for pane in self.panes.values_mut() {
            pane.set_cell_px(cell_px);
        }
    }

    pub fn invalidate_panes(&mut self) {
        for pane in self.panes.values_mut() {
            pane.mark_damaged();
        }
    }

    pub fn flush_pty_writes(&mut self) -> bool {
        let mut any_pending = false;
        for pane in self.panes.values_mut() {
            if pane.pty.flush() {
                any_pending = true;
            }
        }
        any_pending
    }

    pub fn set_color_scheme(&mut self, scheme: crate::vte::ColorScheme) {
        for pane in self.panes.values_mut() {
            pane.set_color_scheme(scheme);
        }
    }
}

/// Non-empty ordered list of tabs with active-tab selection and monotonic ID allocation.
pub(crate) trait TabPanes {
    /// Iterates panes in this tab, skipping the active watched pane when `active_tab` is true.
    #[cfg_attr(not(feature = "attention"), allow(dead_code))]
    fn inactive_panes(&self, active_tab: bool) -> impl Iterator<Item = &Pane>;
    /// Panes in deterministic ascending ID order.
    fn ordered_panes(&self) -> Vec<&Pane>;
}

impl TabPanes for Tab {
    #[inline]
    fn inactive_panes(&self, active_tab: bool) -> impl Iterator<Item = &Pane> {
        let skip = active_tab.then_some(self.active_pane_id());
        self.panes
            .iter()
            .filter(move |&(&id, _)| skip != Some(id))
            .map(|(_, pane)| pane)
    }

    fn ordered_panes(&self) -> Vec<&Pane> {
        let mut panes: Vec<&Pane> = self.panes.values().collect();
        panes.sort_unstable_by_key(|p| p.id);
        panes
    }
}

pub struct Tabs {
    items: Vec<Tab>,
    active_idx: usize,
    /// Tab ID active immediately before the current tab (for `last-tab` toggle).
    prev_active_id: Option<u32>,
    /// Monotonic tab id allocator (id 1 is the initial tab).
    next_id: u32,
}

impl Default for Tabs {
    fn default() -> Self {
        Self::new()
    }
}

impl Tabs {
    #[must_use]
    pub fn new() -> Self {
        Self {
            items: vec![Tab::new(1, "#1".to_string())],
            active_idx: 0,
            prev_active_id: None,
            next_id: 2,
        }
    }

    pub fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &[Tab] {
        &self.items
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [Tab] {
        &mut self.items
    }

    #[inline]
    pub fn iter(&self) -> std::slice::Iter<'_, Tab> {
        self.items.iter()
    }

    #[inline]
    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, Tab> {
        self.items.iter_mut()
    }

    #[cfg(test)]
    pub fn as_mut_vec(&mut self) -> &mut Vec<Tab> {
        &mut self.items
    }

    #[inline]
    #[must_use]
    pub fn get(&self, idx: usize) -> Option<&Tab> {
        self.items.get(idx)
    }

    #[inline]
    pub fn get_mut(&mut self, idx: usize) -> Option<&mut Tab> {
        self.items.get_mut(idx)
    }

    #[inline]
    #[must_use]
    pub const fn active_idx(&self) -> usize {
        self.active_idx
    }

    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    #[must_use]
    pub fn next_idx(&self) -> usize {
        (self.active_idx + 1) % self.items.len()
    }

    #[must_use]
    pub fn prev_idx(&self) -> usize {
        if self.active_idx == 0 {
            self.items.len().saturating_sub(1)
        } else {
            self.active_idx - 1
        }
    }

    #[must_use]
    pub fn idx_by_id(&self, id: u32) -> Option<usize> {
        self.items.iter().position(|t| t.id == id)
    }

    #[must_use]
    pub fn by_id_mut(&mut self, id: u32) -> Option<&mut Tab> {
        self.items.iter_mut().find(|t| t.id == id)
    }

    #[must_use]
    pub fn find_pane(&self, pane_id: u32) -> Option<&Pane> {
        self.items.iter().find_map(|t| t.pane(pane_id))
    }

    pub fn find_pane_mut(&mut self, pane_id: u32) -> Option<&mut Pane> {
        self.items.iter_mut().find_map(|t| t.pane_mut(pane_id))
    }

    #[must_use]
    pub fn locate_pane(&self, pane_id: u32) -> Option<usize> {
        self.items.iter().position(|t| t.contains_pane(pane_id))
    }

    #[must_use]
    pub fn all_empty(&self) -> bool {
        self.items.iter().all(Tab::is_empty)
    }

    #[must_use]
    pub fn total_panes(&self) -> usize {
        self.items.iter().map(Tab::pane_count).sum()
    }

    #[must_use]
    pub fn idx_by_title(&self, query: &str) -> Option<(usize, u32)> {
        let query_clean = query.trim_start_matches('#');
        self.items.iter().enumerate().find_map(|(pos, t)| {
            (t.title.eq_ignore_ascii_case(query)
                || t.title.trim_start_matches('#').eq_ignore_ascii_case(query_clean))
            .then_some((pos, t.id))
        })
    }

    pub fn focus_pane_by_id(&mut self, pane_id: u32) -> Option<(usize, u32)> {
        self.items
            .iter_mut()
            .enumerate()
            .find(|(_, tab)| tab.contains_pane(pane_id))
            .map(|(tab_idx, tab)| {
                tab.focus_pane_if_present(pane_id);
                (tab_idx, tab.id)
            })
    }

    pub fn focus_by_num(&mut self, num: u32) -> Option<FocusMatch> {
        self.focus_pane_by_id(num)
            .map(|(tab_idx, tab_id)| FocusMatch::Pane {
                pane_id: num,
                tab_id,
                tab_idx,
            })
            .or_else(|| {
                self.idx_by_id(num)
                    .map(|tab_idx| FocusMatch::Tab { tab_id: num, tab_idx })
            })
    }

    #[must_use]
    pub fn focus_by_title(&self, query: &str) -> Option<FocusMatch> {
        self.idx_by_title(query)
            .map(|(tab_idx, tab_id)| FocusMatch::Tab { tab_id, tab_idx })
    }

    pub fn focus_by_process(&mut self, query: &str) -> Option<FocusMatch> {
        self.items
            .iter_mut()
            .enumerate()
            .find_map(|(tab_idx, tab)| {
                let (pane_id, process) = tab.focus_pane_by_process(query)?;
                Some(FocusMatch::Process {
                    pane_id,
                    tab_id: tab.id,
                    tab_idx,
                    process,
                })
            })
    }

    pub fn find_focus_target(&mut self, query: &str) -> Option<FocusMatch> {
        query
            .parse::<u32>()
            .ok()
            .and_then(|num| self.focus_by_num(num))
            .or_else(|| self.focus_by_title(query))
            .or_else(|| self.focus_by_process(query))
    }

    #[inline]
    #[must_use]
    pub fn active(&self) -> &Tab {
        &self.items[self.active_idx]
    }

    #[inline]
    pub fn active_mut(&mut self) -> &mut Tab {
        &mut self.items[self.active_idx]
    }

    pub fn push(&mut self, tab: Tab) -> usize {
        let idx = self.items.len();
        self.items.push(tab);
        idx
    }

    pub fn push_and_activate(&mut self, tab: Tab) -> usize {
        if let Some(cur) = self.items.get(self.active_idx) {
            self.prev_active_id = Some(cur.id);
        }
        let idx = self.push(tab);
        self.active_idx = idx;
        idx
    }

    pub fn rename_active(&mut self, title: String) {
        self.items[self.active_idx].title = title;
    }

    #[must_use]
    pub fn last_idx(&self) -> Option<usize> {
        let target_id = self.prev_active_id?;
        self.idx_by_id(target_id)
            .filter(|&idx| idx != self.active_idx)
    }

    /// Switches `active_idx` to `idx`, returning `(prev_pane_id, next_pane_id)`.
    pub fn switch(&mut self, idx: usize) -> Option<(u32, u32)> {
        if idx >= self.items.len() {
            return None;
        }
        if idx != self.active_idx
            && let Some(cur) = self.items.get(self.active_idx)
        {
            self.prev_active_id = Some(cur.id);
        }
        let prev_pane = self.items.get(self.active_idx).map_or(0, |t| t.active_pane_id);
        self.active_idx = idx;
        let next_pane = self.items.get(self.active_idx).map_or(0, |t| t.active_pane_id);
        Some((prev_pane, next_pane))
    }

    /// Removes tab `idx` when multiple tabs exist, returning `(removed_tab, new_active_idx)`.
    pub fn remove(&mut self, idx: usize) -> Option<(Tab, usize)> {
        if self.items.len() <= 1 || idx >= self.items.len() {
            return None;
        }
        let tab = self.items.remove(idx);
        if self.prev_active_id == Some(tab.id) {
            self.prev_active_id = None;
        }
        let new_idx = if self.active_idx > idx {
            self.active_idx - 1
        } else if self.active_idx >= self.items.len() {
            self.items.len() - 1
        } else {
            self.active_idx
        };
        if idx == self.active_idx {
            self.active_idx = new_idx;
            if self.prev_active_id == Some(self.items[new_idx].id) {
                self.prev_active_id = None;
            }
        }
        Some((tab, new_idx))
    }
}

impl<'a> IntoIterator for &'a Tabs {
    type Item = &'a Tab;
    type IntoIter = std::slice::Iter<'a, Tab>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &'a mut Tabs {
    type Item = &'a mut Tab;
    type IntoIter = std::slice::IterMut<'a, Tab>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}
