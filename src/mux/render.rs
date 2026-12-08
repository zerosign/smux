use std::collections::HashMap;
use std::io;

use crate::layout::bsp::{Pos, Rect};
use crate::layout::geom::cells;
use crate::mux::attention;
use crate::mux::osc_7501::Attention;
use crate::mux::pane::Pane;
use crate::mux::session::{InteractionMode, Session};
use crate::term::cursor::{CursorShape, CursorStyle};
use crate::ui::compositor::{Compositor, FrameTx, Widget};
use crate::ui::simd::RenderExtras;
use crate::ui::tabbar::{BarPass, ChromeOverlay};
use crate::vte::{HostEvent, HostMirrors};

fn highlight_pane_selection(
    pane: &Pane,
    clipped: Rect,
    compositor: &mut Compositor,
    bg: u32,
    fg: u32,
) {
    let Some(sel) = pane.selection() else {
        return;
    };
    let x0 = clipped.x as usize;
    let w = clipped.width as usize;
    let inner_h = clipped.height as usize;
    for r in 0..inner_h {
        let line = pane.abs_line(r);
        let Some((c_start, c_end)) = sel.col_range(line, w) else {
            continue;
        };
        let (c_start, c_end) = {
            let cells = pane.line_cells(line);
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

impl Session {
    fn render_tab_bar(&mut self) {
        let active_tab = self.workspace.active_tab();
        let rename = match &self.interaction {
            InteractionMode::RenamingTab(s) => Some(ChromeOverlay::Rename(s.as_str())),
            _ => None,
        };
        let search_prompt = active_tab
            .active_pane()
            .and_then(|p| p.copy_mode())
            .and_then(|cm| cm.search_input().map(|s| format!("/{s}")));

        let attention =
            attention::tab_attention(self.workspace.tabs(), self.workspace.active_tab_idx());
        self.tab_bar.note_attention(&attention);

        let tabs_meta: Vec<(u32, &str, Option<char>)> = self
            .workspace
            .tabs()
            .iter()
            .enumerate()
            .map(|(i, t)| {
                (
                    t.id,
                    t.title.as_str(),
                    attention.get(i).copied().flatten().map(Attention::glyph),
                )
            })
            .collect();
        let overlay = rename.or(search_prompt.as_deref().map(ChromeOverlay::Search));
        self.tab_bar.draw_if_needed(
            &BarPass {
                tabs: &tabs_meta,
                active_idx: self.workspace.active_tab_idx(),
                screen_cols: self.screen_cols,
                overlay,
            },
            &mut self.compositor,
            &self.theme,
        );
    }

    fn compose_panes(&mut self, screen_rect: Rect) {
        let active_tab = self.workspace.active_tab_mut();
        let is_single_pane = active_tab.pane_count() == 1 || active_tab.zoomed_pane().is_some();
        let zoomed_id = active_tab.zoomed_pane();
        let active_pane_id = active_tab.active_pane_id();

        for (&pane_id, pane) in active_tab.panes_mut() {
            if zoomed_id.is_some_and(|z| z != pane_id) {
                continue;
            }
            let clipped = pane.bound().clip(screen_rect);
            if clipped.width == 0 || clipped.height == 0 {
                pane.clear_damage();
                continue;
            }
            let inner_h = clipped.height as usize;

            if pane.is_scrolled_back() {
                let total_lines = pane.total_lines();
                let start_line = total_lines.saturating_sub(inner_h + pane.viewport().scroll_offset());
                for r in 0..inner_h {
                    let line_cells = pane.line_cells(start_line + r);
                    self.compositor.blit_row(clipped, r, line_cells);
                }
            } else {
                let max_rows = inner_h.min(pane.grid.height());
                let overlay = pane.grid.host().sixel_overlay();
                let touched = pane.grid.host_mut().take_sixel_touched_rows();
                for r in pane.viewport().damage() {
                    if r < max_rows {
                        self.compositor
                            .blit_row(clipped, r, pane.grid.row_cells(r));
                    }
                }
                if let Some(ov) = overlay {
                    for r in &touched {
                        if r < max_rows && r >= ov.y as usize && (cells(r)) < ov.bottom() {
                            let strip =
                                Rect::new(clipped.x + ov.x, clipped.y + cells(r), ov.width, 1)
                                    .clip(clipped);
                            self.compositor.force_reemit(strip);
                        }
                    }
                }
                if !pane.grid.host().graphics_is_empty() {
                    let gtouched = pane.grid.host_mut().take_graphics_touched_rows();
                    let rects = pane.grid.host().graphics_rects();
                    for r in &gtouched {
                        if r < max_rows {
                            for ov in &rects {
                                if r >= ov.y as usize && (cells(r)) < ov.bottom() {
                                    let strip = Rect::new(
                                        clipped.x + ov.x,
                                        clipped.y + cells(r),
                                        ov.width,
                                        1,
                                    )
                                    .clip(clipped);
                                    self.compositor.force_reemit(strip);
                                }
                            }
                        }
                    }
                }
            }
            pane.clear_damage();
            highlight_pane_selection(
                pane,
                clipped,
                &mut self.compositor,
                self.theme.selection_bg,
                self.theme.selection_fg,
            );
        }

        if !is_single_pane {
            active_tab
                .bsp_arena()
                .for_each_split_line(active_pane_id, |line| {
                    line.draw(&mut self.compositor, &self.theme);
                });
        }

        if let InteractionMode::Switcher(ref mut tree) = self.interaction
            && tree.is_dirty()
        {
            tree.draw(&mut self.compositor, &self.theme);
        }
    }

    /// Composites damaged panes, overlays, and host graphics, then flushes the differential frame to stdout.
    ///
    /// # Errors
    /// Returns an `io::Error` if flushing the rendered [`FrameBuffer`] to the host terminal fails.
    pub fn render_frame(&mut self) -> io::Result<()> {
        if !self.needs_render {
            return Ok(());
        }

        self.render_tab_bar();
        let screen_rect = self.workspace_rect();
        self.compose_panes(screen_rect);

        // If a pane that previously emitted Sixel cleared/exited its screen, invalidate
        // the Sixel backing buffer so blank cells erase leftover outer-terminal pixels.
        let mut any_sixel_cleared = false;
        for (_, pane) in self.workspace.active_tab_mut().panes_mut() {
            if pane.grid.host_mut().take_sixel_cleared() {
                any_sixel_cleared = true;
            }
        }
        if any_sixel_cleared {
            self.compositor.invalidate_sixel();
        }

        // 3. Differential scan and escape sequence emission
        let active_tab = self.workspace.active_tab();
        let zoomed_id = active_tab.zoomed_pane();
        let has_extras = active_tab.panes().values().any(|p| p.grid.has_extras());

        let mut screen_ul: HashMap<(usize, usize), u32> = HashMap::new();
        let mut screen_links: HashMap<(usize, usize), &str> = HashMap::new();
        let active_graphemes: &[String] = active_tab
            .active_pane()
            .map_or(&[], |p| p.grid.grapheme_pool());

        if has_extras {
            for (&pane_id, pane) in active_tab.panes() {
                if zoomed_id.is_some_and(|z| z != pane_id) || pane.is_scrolled_back() {
                    continue;
                }
                let rect = pane.bound();
                pane.grid
                    .collect_visible_extras(rect, &mut screen_ul, &mut screen_links);
            }
        }

        let extras_ref = if has_extras {
            Some(RenderExtras {
                ul_colors: &screen_ul,
                links: &screen_links,
                graphemes: active_graphemes,
            })
        } else {
            None
        };

        let (cursor_pos, cursor_style) = self.cursor_state(screen_rect);

        let mut pending_host_events = Vec::new();
        {
            let mut tx = self.compositor.begin_render_tx(&mut self.display);
            tx.diff(extras_ref.as_ref());

            let active_tab = self.workspace.active_tab_mut();
            let active_id = active_tab.active_pane_id();
            let zoomed_id = active_tab.zoomed_pane();
            for (&pane_id, pane) in active_tab.panes_mut() {
                if zoomed_id.is_some_and(|z| z != pane_id) {
                    continue;
                }
                let pane_rect = pane.bound();
                let live_view = !pane.is_scrolled_back();
                if pane_id == active_id {
                    for event in pane.grid.host_mut().drain_events() {
                        match event {
                            HostEvent::Sixel { pos, data } if live_view => {
                                let sixel_pos = pane_rect.clamp_local(pos, screen_rect);
                                tx.write_sixel(sixel_pos, &data);
                            }
                            HostEvent::Sixel { .. } => {}
                            other => pending_host_events.push(other),
                        }
                    }
                } else if live_view {
                    for (pos, data) in pane.grid.host_mut().drain_sixel_events() {
                        let sixel_pos = pane_rect.clamp_local(pos, screen_rect);
                        tx.write_sixel(sixel_pos, &data);
                    }
                }
            }

            tx.finish_frame(cursor_pos, cursor_style);
            Self::flush_events_to(
                &mut self.workspace,
                &mut self.prev_active_key,
                &mut tx,
                pending_host_events,
            );
            let _ = tx.commit(cursor_pos, cursor_style)?;
        }

        self.needs_render = false;
        Ok(())
    }

    fn cursor_state(&self, screen_rect: Rect) -> (Pos, CursorStyle) {
        if self.interaction.is_switcher() {
            return (
                Pos::ZERO,
                CursorStyle {
                    shape: CursorShape::Default,
                    deccsusr_blink: false,
                    mode12_blink: false,
                    visible: false,
                },
            );
        }
        let Some(pane) = self.workspace.active_pane() else {
            return (Pos::ZERO, CursorStyle::DEFAULT);
        };
        let rect = pane.bound();
        if pane.is_scrolled_back() {
            let pos = pane
                .copy_mode()
                .map_or(crate::layout::bsp::GridPos::ZERO, |c| c.cursor());
            (
                rect.clamp_local(pos, screen_rect),
                CursorStyle {
                    shape: CursorShape::Block,
                    deccsusr_blink: false,
                    mode12_blink: false,
                    visible: true,
                },
            )
        } else {
            (
                rect.clamp_local(pane.grid.cursor_pos(), screen_rect),
                pane.grid.cursor_style(),
            )
        }
    }

    fn flush_events_to(
        workspace: &mut crate::mux::workspace::Workspace,
        prev_active_key: &mut Option<(usize, u32)>,
        tx: &mut impl FrameTx,
        pending_host_events: Vec<HostEvent>,
    ) {
        // ── Attention drain (docs/62 §2.1) ────────────────────────────────────
        // Notifications: re-emitted from ANY pane, enriched with the pane
        // attribution the host cannot know. Presentational events (APC/pointer):
        // visible pane only — stale events from hidden panes are dropped, which
        // also ends the unbounded-queue behavior. Bells: visible pane forwards
        // raw BEL (foot's own urgent/beep policy applies); a pane that just
        // became visible consumes its latch silently (arrival == acknowledgment);
        // hidden panes keep latches as the badge source.
        let active_visible = (
            workspace.active_tab_idx(),
            workspace.active_tab().active_pane_id(),
        );
        // On the very first rendered frame there is no previous focus: the
        // pane has been watched since spawn, so its bells forward normally.
        let was_same_active = match *prev_active_key {
            None => true,
            Some(key) => key == active_visible,
        };

        let active_tab = workspace.active_tab();
        let active_label = active_tab
            .pane(active_visible.1)
            .map(|pane| attention::attention_label(active_tab.id, pane));

        // Host-mirror diff for out-of-grid pane metadata (docs/63 pattern):
        // emit only on change, clear when the newly active pane never set it.
        let mirrors = active_tab
            .pane(active_visible.1)
            .map_or_else(HostMirrors::default, |p| p.grid.host().mirrors());
        tx.sync_mirrors(mirrors);

        for event in pending_host_events {
            match event {
                HostEvent::Notification { title, msg } => {
                    if let Some(label) = active_label.as_deref() {
                        let seq = attention::attention_seq(label, &title, &msg);
                        tx.write_raw(&seq);
                    }
                }
                HostEvent::ApcForward(apc) => {
                    tx.write_apc(&apc);
                }
                HostEvent::ClipboardWrite { target, data } => {
                    tx.write_raw(&format!("\x1b]52;{target};{data}\x1b\\"));
                }
                // Pane-local pointer shape was stored by the OSC handler and
                // the mirror diff above owns emission; Sixel reaches the
                // host through its own blit path — neither needs a frame here.
                HostEvent::PointerShape(_) | HostEvent::Sixel { .. } => {}
            }
        }

        workspace.drain_attention(active_visible, was_same_active, tx.frame_buf_mut());
        *prev_active_key = Some(active_visible);
    }

}
