use std::collections::HashMap;
use std::io;

use crate::layout::bsp::{CellPx, Rect, SplitAxis, SplitRatio};
use crate::mux::pane::Drain;
pub use crate::mux::pane::Pane;
pub use crate::mux::tab::{StashedPane, Tab, Tabs};

/// Owns the tab collection, monotonic pane ID allocator, stashed panes,
/// and child-PID lookup table.
pub struct Workspace {
    tabs: Tabs,
    next_pane_id: u32,
    /// Session-wide pool of stashed / parked background panes.
    stashed: HashMap<u32, StashedPane>,
    /// Maps child process PID -> pane ID for SIGCHLD-based exit detection.
    pid_to_pane: HashMap<u32, u32>,
}

pub enum FocusMatch {
    Pane { pane_id: u32, tab_id: u32, tab_idx: usize },
    Tab { tab_id: u32, tab_idx: usize },
    Process { pane_id: u32, tab_id: u32, tab_idx: usize, process: String },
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
            tabs: Tabs::new(),
            next_pane_id: 1,
            stashed: HashMap::new(),
            pid_to_pane: HashMap::new(),
        }
    }

    pub fn alloc_tab_id(&mut self) -> u32 {
        self.tabs.alloc_id()
    }

    pub fn alloc_pane_id(&mut self) -> u32 {
        let id = self.next_pane_id;
        self.next_pane_id += 1;
        id
    }

    #[inline]
    #[must_use]
    pub const fn next_pane_id(&self) -> u32 {
        self.next_pane_id
    }

    #[inline]
    #[must_use]
    pub fn tabs(&self) -> &[Tab] {
        self.tabs.as_slice()
    }

    #[cfg(test)]
    pub fn tabs_mut(&mut self) -> &mut Vec<Tab> {
        self.tabs.as_mut_vec()
    }

    #[inline]
    #[must_use]
    pub fn tab(&self, idx: usize) -> Option<&Tab> {
        self.tabs.get(idx)
    }

    #[inline]
    pub fn tab_mut(&mut self, idx: usize) -> Option<&mut Tab> {
        self.tabs.get_mut(idx)
    }

    #[inline]
    #[must_use]
    pub const fn active_tab_idx(&self) -> usize {
        self.tabs.active_idx()
    }

    #[inline]
    #[must_use]
    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    #[inline]
    #[must_use]
    pub const fn stashed(&self) -> &HashMap<u32, StashedPane> {
        &self.stashed
    }

    #[inline]
    #[must_use]
    pub const fn pid_to_pane(&self) -> &HashMap<u32, u32> {
        &self.pid_to_pane
    }

    #[must_use]
    pub fn tab_idx_by_id(&self, id: u32) -> Option<usize> {
        self.tabs.idx_by_id(id)
    }

    pub fn push_tab(&mut self, tab: Tab) -> usize {
        self.tabs.push(tab)
    }

    pub fn rename_active_tab(&mut self, title: String) {
        self.tabs.rename_active(title);
    }

    /// Switches `active_tab_idx` to `idx`, returning `(prev_pane_id, next_pane_id)`.
    pub fn switch_tab(&mut self, idx: usize) -> Option<(u32, u32)> {
        self.tabs.switch(idx)
    }

    /// Removes tab `idx` when multiple tabs exist, returning `(removed_tab, new_active_idx)`.
    pub fn remove_tab(&mut self, idx: usize) -> Option<(Tab, usize)> {
        self.tabs.remove(idx)
    }

    pub fn track_pid(&mut self, pid: u32, pane_id: u32) {
        if pid > 0 {
            self.pid_to_pane.insert(pid, pane_id);
        }
    }

    pub fn untrack_pid(&mut self, pid: u32) {
        self.pid_to_pane.remove(&pid);
    }

    pub fn take_pane_for_pid(&mut self, pid: u32) -> Option<u32> {
        self.pid_to_pane.remove(&pid)
    }

    pub fn remove_stashed(&mut self, pane_id: u32) -> Option<StashedPane> {
        self.stashed.remove(&pane_id)
    }

    pub fn set_cell_px(&mut self, cell_px: CellPx) {
        for tab in &mut self.tabs {
            tab.set_cell_px(cell_px);
        }
    }

    pub fn resize_all(&mut self, bounds: Rect) {
        for tab in &mut self.tabs {
            tab.resize_all(bounds);
        }
    }

    pub fn invalidate_active_panes(&mut self) {
        self.tabs.active_mut().invalidate_panes();
    }

    pub fn mark_all_panes_damaged(&mut self) {
        for tab in &mut self.tabs {
            tab.invalidate_panes();
        }
        for stashed in self.stashed.values_mut() {
            stashed.pane.mark_damaged();
        }
    }

    pub fn flush_pty_writes(&mut self) -> bool {
        let mut any_pending = false;
        for tab in &mut self.tabs {
            if tab.flush_pty_writes() {
                any_pending = true;
            }
        }
        any_pending
    }

    pub fn apply_theme(&mut self, scheme: crate::vte::host::ColorScheme) {
        for tab in &mut self.tabs {
            tab.apply_theme(scheme);
        }
        for stashed in self.stashed.values_mut() {
            stashed.pane.apply_color_scheme(scheme);
        }
    }

    pub fn resize_split(&mut self, node_id: usize, ratio: SplitRatio) {
        self.active_tab_mut().resize_split(node_id, ratio);
    }

    pub fn focus_pane_in_active_tab(&mut self, pane_id: u32) -> Option<u32> {
        self.active_tab_mut().focus_pane(pane_id)
    }

    pub fn focus_pane_at(&mut self, tab_idx: usize, pane_id: u32) -> Option<(u32, u32)> {
        let (prev_id, _) = self.tabs.switch(tab_idx)?;
        self.tabs.active_mut().focus_pane_if_present(pane_id);
        Some((prev_id, pane_id))
    }

    pub fn find_focus_target(&mut self, query: &str) -> Option<FocusMatch> {
        query
            .parse::<u32>()
            .ok()
            .and_then(|num| {
                self.tabs
                    .focus_pane_by_id(num)
                    .map(|(tab_idx, tab_id)| FocusMatch::Pane {
                        pane_id: num,
                        tab_id,
                        tab_idx,
                    })
                    .or_else(|| {
                        self.tabs
                            .idx_by_id(num)
                            .map(|tab_idx| FocusMatch::Tab { tab_id: num, tab_idx })
                    })
            })
            .or_else(|| {
                self.tabs
                    .idx_by_title(query)
                    .map(|(tab_idx, tab_id)| FocusMatch::Tab { tab_id, tab_idx })
            })
            .or_else(|| {
                self.tabs
                    .iter_mut()
                    .enumerate()
                    .find_map(|(tab_idx, tab)| {
                        let (pane_id, process) = tab.panes().iter().find_map(|(&p_id, pane)| {
                            pane.display_process()
                                .filter(|name| name.eq_ignore_ascii_case(query))
                                .map(|name| (p_id, name))
                        })?;
                        let tab_id = tab.id;
                        tab.focus_pane_if_present(pane_id);
                        Some(FocusMatch::Process {
                            pane_id,
                            tab_id,
                            tab_idx,
                            process,
                        })
                    })
            })
    }

    pub(crate) fn drain_pane(&mut self, pane_id: u32, buf: &mut [u8], max_reads: usize) -> Option<(bool, Drain)> {
        if let Some(pane) = self.tabs.find_pane_mut(pane_id) {
            Some((true, pane.drain(buf, max_reads)))
        } else if let Some(stashed) = self.stashed.get_mut(&pane_id) {
            Some((false, stashed.pane.drain(buf, max_reads)))
        } else {
            None
        }
    }

    pub fn drain_attention(
        &mut self,
        active_visible: (usize, u32),
        was_same_active: bool,
        buf: &mut crate::ui::sink::FrameBuffer,
    ) {
        crate::mux::attention::drain(
            self.tabs.as_mut_slice(),
            &mut self.stashed,
            active_visible,
            was_same_active,
            buf,
        );
    }

    pub fn insert_pane_in_active_tab(&mut self, pane: Pane, rect: Rect) -> bool {
        self.active_tab_mut().insert_pane(pane, rect)
    }

    /// Splits the active pane in BSP tree, returning the new pane's rect.
    ///
    /// # Errors
    /// Returns an `io::Error` if BSP splitting fails.
    pub fn split_pane_tree(&mut self, new_pane_id: u32, axis: SplitAxis) -> io::Result<Rect> {
        self.active_tab_mut().split_pane_tree(new_pane_id, axis)
    }

    pub fn insert_split_pane(&mut self, pane: Pane) {
        self.active_tab_mut().insert_split_pane(pane);
    }

    pub fn remove_pane_in_tab(&mut self, tab_idx: usize, pane_id: u32) -> (Option<Pane>, u32, bool) {
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return (None, 0, false);
        };
        tab.remove_pane(pane_id)
    }

    pub fn toggle_zoom(&mut self, bounds: Rect) -> bool {
        self.active_tab_mut().toggle_zoom(bounds)
    }

    #[inline]
    #[must_use]
    pub fn is_zoomed(&self) -> bool {
        self.active_tab().is_zoomed()
    }

    pub fn write_to_pane(&mut self, pane_id: u32, data: &[u8]) -> Option<bool> {
        self.active_tab_mut()
            .pane_mut(pane_id)
            .map(|p| p.pty.write(data))
    }

    #[inline]
    #[must_use]
    pub fn active_tab(&self) -> &Tab {
        self.tabs.active()
    }

    #[inline]
    pub fn active_tab_mut(&mut self) -> &mut Tab {
        self.tabs.active_mut()
    }

    #[must_use]
    pub fn active_pane(&self) -> Option<&Pane> {
        self.active_tab().active_pane()
    }

    pub fn active_pane_mut(&mut self) -> Option<&mut Pane> {
        self.active_tab_mut().active_pane_mut()
    }

    /// Looks up a live or stashed pane by id.
    #[must_use]
    pub fn pane(&self, pane_id: u32) -> Option<&Pane> {
        self.tabs
            .find_pane(pane_id)
            .or_else(|| self.stashed.get(&pane_id).map(|s| &s.pane))
    }

    /// Mutably looks up a live or stashed pane by id.
    pub fn pane_mut(&mut self, pane_id: u32) -> Option<&mut Pane> {
        self.tabs
            .find_pane_mut(pane_id)
            .or_else(|| self.stashed.get_mut(&pane_id).map(|s| &mut s.pane))
    }

    /// Returns the index of the tab that owns `pane_id`, if any.
    #[must_use]
    pub fn locate_pane(&self, pane_id: u32) -> Option<usize> {
        self.tabs.locate_pane(pane_id)
    }

    /// Returns `true` when every tab has zero panes.
    #[must_use]
    pub fn all_empty(&self) -> bool {
        self.tabs.all_empty()
    }

    #[must_use]
    pub fn next_tab_idx(&self) -> usize {
        self.tabs.next_idx()
    }

    #[must_use]
    pub fn prev_tab_idx(&self) -> usize {
        self.tabs.prev_idx()
    }

    #[must_use]
    pub fn active_pane_size(&self) -> (u16, u16) {
        self.active_pane().map_or((80, 24), Pane::size)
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
        self.active_tab_mut().focus_direction(dir_x, dir_y)
    }

    pub fn focus_next_pane(&mut self) -> Option<(u32, u32)> {
        self.active_tab_mut().focus_next()
    }

    /// Toggles the active split axis between Horizontal and Vertical.
    ///
    /// # Errors
    /// Returns an error string if there is no active pane or [`BspArena::toggle_split_axis`] fails.
    pub fn flip_split(&mut self) -> Result<SplitAxis, String> {
        self.active_tab_mut().flip_split()
    }

    /// Swaps the active pane with its immediate sibling in the split tree.
    ///
    /// # Errors
    /// Returns an error string if there is no active pane or [`BspArena::swap_sibling`] fails.
    pub fn swap_pane(&mut self) -> Result<u32, String> {
        self.active_tab_mut().swap_pane()
    }

    /// Validates and returns `(active_tab_idx, active_pane_id)` eligible for stashing.
    ///
    /// # Errors
    /// Returns an error string if no pane can be stashed.
    pub fn validate_stash(&self) -> Result<(usize, u32), String> {
        if self.tabs.is_empty() {
            return Err("No active tab".to_string());
        }
        let total_visible_panes = self.tabs.total_panes();
        if total_visible_panes <= 1 {
            return Err("Cannot stash the only remaining visible pane in session".to_string());
        }
        let active_tab_idx = self.tabs.active_idx();
        let active_tab = self.tabs.active();
        let target_pane_id = active_tab.active_pane_id();
        if target_pane_id == 0 || !active_tab.contains_pane(target_pane_id) {
            return Err("No active pane to stash".to_string());
        }
        Ok((active_tab_idx, target_pane_id))
    }

    /// Moves `(active_tab_idx, target_pane_id)` into `self.stashed` and collapses its split.
    /// Returns `(origin_axis, tab_now_empty_with_siblings)`.
    ///
    /// # Panics
    /// Panics only if `target_pane_id` is missing from `tabs[active_tab_idx]`.
    pub fn stash_pane_at(&mut self, active_tab_idx: usize, target_pane_id: u32) -> (Option<SplitAxis>, bool) {
        let tab_count = self.tabs.len();
        let active_tab = self.tabs.get_mut(active_tab_idx).expect("active_tab_idx valid");
        let (pane, origin_axis) = active_tab
            .stash_remove_pane(target_pane_id)
            .expect("target_pane_id present in active tab");
        let tab_id = active_tab.id;
        let close_empty = active_tab.is_empty() && tab_count > 1;
        self.stashed.insert(
            target_pane_id,
            StashedPane {
                pane,
                origin_tab_id: tab_id,
                origin_axis,
                stashed_at: std::time::Instant::now(),
            },
        );
        (origin_axis, close_empty)
    }

    /// Restores a stashed pane into the active tab or a new fallback tab.
    ///
    /// # Errors
    /// Returns an error string if `pane_id` is not in `self.stashed`.
    pub fn restore_pane(&mut self, pane_id: u32, bounds: Rect) -> Result<u32, String> {
        let stashed = self
            .stashed
            .remove(&pane_id)
            .ok_or_else(|| format!("Stashed pane #{pane_id} not found"))?;
        let preferred_axis = stashed.origin_axis;
        let pane = stashed.pane;

        if self.tabs.is_empty() {
            let new_id = self.alloc_tab_id();
            let mut tab = Tab::new(new_id, format!("#{new_id}"));
            tab.place_initial_pane(pane, bounds);
            self.tabs.push_and_activate(tab);
            return Ok(pane_id);
        }

        if self.tabs.active().is_empty() {
            self.tabs.active_mut().place_initial_pane(pane, bounds);
            return Ok(pane_id);
        }

        self.tabs.active_mut().clear_zoom();
        let (active_w, active_h) = self.active_pane_size();
        let axis = preferred_axis.unwrap_or_else(|| {
            if active_w >= active_h.saturating_mul(2) {
                SplitAxis::Vertical
            } else {
                SplitAxis::Horizontal
            }
        });

        if let Some(pane) = self.tabs.active_mut().restore_split_pane(pane, axis) {
            log::info!(
                "Pane space too small to split; restoring stashed pane #{pane_id} to a new tab"
            );
            let new_id = self.alloc_tab_id();
            let mut tab = Tab::new(new_id, format!("#{new_id}"));
            tab.place_initial_pane(pane, bounds);
            self.tabs.push_and_activate(tab);
        } else {
            log::info!("Restored stashed pane #{pane_id} (axis: {axis:?}) as split in active tab");
        }
        Ok(pane_id)
    }
}
