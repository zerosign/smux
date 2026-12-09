use std::io;

use crate::input::bindings::{Action, InputEvent};
use crate::input::copy_mode::CopyInput;
use crate::input::mouse::{
    MouseButton, MouseEvent, MouseEventKind, parse_sgr_mouse, virtualize_mouse_for_pane,
};
use crate::layout::bsp::{GridSize, ResizeDirection, SplitAxis};
use crate::mux::pty::{open_pty, spawn_login_shell};
use crate::mux::session::{InteractionMode, Session, SplitDragState};
use crate::ui::switcher::{PaneSwitcher, PaneSwitcherEntry, PaneSwitcherTarget, SwitcherInput};
use crate::ui::tabbar::TabBarAction;

#[inline]
fn has_decckm_toggle(bytes: &[u8]) -> bool {
    bytes
        .windows(3)
        .any(|w| matches!(w, [0x1b, b'[', b'A' | b'B' | b'C' | b'D' | b'H' | b'F']))
}

#[inline]
#[must_use]
pub fn rewrite_decckm_keys(bytes: &[u8], cursor_key_mode: bool) -> std::borrow::Cow<'_, [u8]> {
    if !cursor_key_mode || bytes.is_empty() || !has_decckm_toggle(bytes) {
        return std::borrow::Cow::Borrowed(bytes);
    }

    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some((&b, tail)) = rest.split_first() {
        if b == 0x1b
            && let [b'[', dir @ (b'A' | b'B' | b'C' | b'D' | b'H' | b'F'), next @ ..] = tail
        {
            out.extend_from_slice(&[0x1b, b'O', *dir]);
            rest = next;
        } else {
            out.push(b);
            rest = tail;
        }
    }
    std::borrow::Cow::Owned(out)
}

impl Session {
    pub fn open_switcher(&mut self) {
        let mut entries = Vec::new();
        let mut selected_idx = 0;
        let active_tab_idx = self.workspace.active_tab_idx();

        for (tab_idx, tab) in self.workspace.tabs().iter().enumerate() {
            let is_active_tab = tab_idx == active_tab_idx;
            let pane_count = tab.pane_count();
            let pane_str = if pane_count == 1 {
                "1 pane".to_string()
            } else {
                format!("{pane_count} panes")
            };
            let tab_title = if tab.title.is_empty() {
                format!("#{}", tab.id)
            } else {
                tab.title.clone()
            };

            let tab_entry_idx = entries.len();
            if is_active_tab && tab.is_empty() {
                selected_idx = tab_entry_idx;
            }

            entries.push(PaneSwitcherEntry {
                target: PaneSwitcherTarget::Tab { tab_idx },
                title: format!("{tab_idx}: \"{tab_title}\""),
                detail: format!("[{pane_str}]"),
                is_active: is_active_tab,
                is_stashed: false,
                depth: 0,
            });

            let mut pane_ids: Vec<u32> = tab.panes().keys().copied().collect();
            pane_ids.sort_unstable();

            for (p_idx, &p_id) in pane_ids.iter().enumerate() {
                let pane = &tab.panes()[&p_id];
                let is_active_pane = is_active_tab && p_id == tab.active_pane_id();
                if is_active_pane {
                    selected_idx = entries.len();
                }

                let proc_name = pane
                    .display_process()
                    .unwrap_or_else(|| "shell".to_string());

                let is_last = p_idx + 1 == pane_ids.len();
                let tree_char = if is_last { "└─" } else { "├─" };
                let (w, h) = pane.size();

                entries.push(PaneSwitcherEntry {
                    target: PaneSwitcherTarget::Pane {
                        tab_idx,
                        pane_id: p_id,
                    },
                    title: format!("  {tree_char} Pane #{p_id}: \"{proc_name}\""),
                    detail: format!("[{w}x{h}]"),
                    is_active: is_active_pane,
                    is_stashed: false,
                    depth: 1,
                });
            }
        }

        // Append stashed background panes if any are parked in session
        if !self.workspace.stashed().is_empty() {
            let mut stashed_ids: Vec<u32> = self.workspace.stashed().keys().copied().collect();
            stashed_ids.sort_unstable();

            for (s_idx, &s_id) in stashed_ids.iter().enumerate() {
                let stashed = &self.workspace.stashed()[&s_id];
                let proc_name = stashed
                    .pane
                    .display_process()
                    .unwrap_or_else(|| "background".to_string());

                let elapsed_secs = stashed.stashed_at.elapsed().as_secs();
                let time_str = if elapsed_secs < 60 {
                    format!("{elapsed_secs}s ago")
                } else {
                    format!("{}m ago", elapsed_secs / 60)
                };

                let is_last = s_idx + 1 == stashed_ids.len();
                let tree_char = if is_last { "└─" } else { "├─" };

                entries.push(PaneSwitcherEntry {
                    target: PaneSwitcherTarget::StashedPane { pane_id: s_id },
                    title: format!("  {tree_char} [Stashed] Pane #{s_id}: \"{proc_name}\""),
                    detail: format!("[stashed {time_str}]"),
                    is_active: false,
                    is_stashed: true,
                    depth: 1,
                });
            }
        }

        self.interaction = InteractionMode::Switcher(PaneSwitcher::new(entries, selected_idx));
        self.compositor.mark_all_dirty();
        self.tab_bar.mark_dirty();
        self.needs_render = true;
    }

    pub fn close_switcher(&mut self) {
        if self.interaction.is_switcher() {
            self.interaction = InteractionMode::Normal;
            self.invalidate_all();
        }
    }

    pub fn select_switcher_target(&mut self, target: PaneSwitcherTarget) {
        match target {
            PaneSwitcherTarget::Tab { tab_idx } => {
                self.switch_tab(tab_idx);
            }
            PaneSwitcherTarget::Pane { tab_idx, pane_id } => {
                if let Some((prev_id, next_id)) = self.workspace.focus_pane_at(tab_idx, pane_id) {
                    self.update_pane_focus(prev_id, next_id);
                }
            }
            PaneSwitcherTarget::StashedPane { pane_id } => {
                let _ = self.restore_pane(pane_id);
            }
        }
        self.interaction = InteractionMode::Normal;
        self.invalidate_all();
    }

    fn handle_switcher_mouse(&mut self, event: &MouseEvent) -> bool {
        let InteractionMode::Switcher(ref mut tree) = self.interaction else {
            return false;
        };
        let (col, row) = (event.col, event.row);
        match event.kind {
            MouseEventKind::Press(MouseButton::Left) => {
                if let Some(target) = tree.handle_mouse_click(col, row) {
                    self.select_switcher_target(target);
                } else if !tree.is_inside_box(col, row) {
                    self.close_switcher();
                }
            }
            MouseEventKind::Press(MouseButton::WheelUp) => {
                tree.move_up();
                self.needs_render = true;
            }
            MouseEventKind::Press(MouseButton::WheelDown) => {
                tree.move_down();
                self.needs_render = true;
            }
            _ => {}
        }
        true
    }

    fn handle_tab_bar_mouse(&mut self, event: &MouseEvent) {
        match event.kind {
            MouseEventKind::Press(MouseButton::Left) => {
                let col_0 = event.col.saturating_sub(1);
                if let Some(action) = self.tab_bar.handle_click(col_0) {
                    match action {
                        TabBarAction::SelectTab(idx) => self.switch_tab(idx),
                        TabBarAction::CloseTab(idx) => {
                            self.close_tab(idx);
                        }
                        TabBarAction::NewTab => {
                            let _ = self.new_tab(None);
                        }
                    }
                }
            }
            MouseEventKind::Press(MouseButton::WheelUp) if self.workspace.active_tab_idx() > 0 => {
                self.switch_tab(self.workspace.active_tab_idx() - 1);
            }
            MouseEventKind::Press(MouseButton::WheelDown)
                if self.workspace.active_tab_idx() + 1 < self.workspace.tab_count() =>
            {
                self.switch_tab(self.workspace.active_tab_idx() + 1);
            }
            _ => {}
        }
    }

    fn handle_split_drag_mouse(&mut self, event: &MouseEvent) -> bool {
        let InteractionMode::DraggingSplit(drag) = self.interaction else {
            return false;
        };
        let (col_0, row_0) = (event.col.saturating_sub(1), event.row.saturating_sub(1));
        match event.kind {
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(ratio) = drag.axis.drag_ratio(drag.bounds, col_0, row_0) {
                    self.workspace.resize_split(drag.split_node_id, ratio);
                    self.apply_layout_effect(crate::mux::session::LayoutEffect::TabGeometry(
                        self.workspace.active_tab_idx(),
                    ));
                }
                true
            }
            MouseEventKind::Release(MouseButton::Left) => {
                self.interaction = InteractionMode::Normal;
                self.needs_render = true;
                true
            }
            _ => false,
        }
    }

    pub fn handle_mouse(&mut self, event: &MouseEvent) {
        let (col, row) = (event.col, event.row); // 1-based from SGR

        if self.handle_switcher_mouse(event) {
            return;
        }

        let tab_row_1based = self.tab_bar.row(self.screen_rows) + 1;
        let is_drag_or_release = matches!(
            event.kind,
            MouseEventKind::Drag(_) | MouseEventKind::Release(_)
        );
        if row == tab_row_1based && !is_drag_or_release {
            self.handle_tab_bar_mouse(event);
            return;
        }

        if self.handle_split_drag_mouse(event) {
            return;
        }

        // Check if mouse press lands on a split divider
        if let MouseEventKind::Press(MouseButton::Left) = event.kind {
            let active_tab = self.workspace.active_tab();
            if active_tab.pane_count() > 1 && active_tab.zoomed_pane().is_none() {
                let col_0 = col.saturating_sub(1);
                let row_0 = row.saturating_sub(1);
                if let Some((node_id, axis, bounds)) = active_tab.find_divider_at(col_0, row_0) {
                    self.interaction = InteractionMode::DraggingSplit(SplitDragState {
                        split_node_id: node_id,
                        axis,
                        bounds,
                    });
                    return;
                }
            }
        }

        // 2. Pane hit-testing
        let pane_id = {
            let active_tab = self.workspace.active_tab();
            let hit_pane_id = active_tab
                .panes()
                .iter()
                .find(|(_, pane)| pane.bound().contains_1based(col, row))
                .map(|(&id, _)| id);

            match hit_pane_id {
                Some(id) => id,
                None if is_drag_or_release => active_tab.active_pane_id(),
                None => return,
            }
        };

        if let MouseEventKind::Press(MouseButton::Left) = event.kind
            && let Some(prev_id) = self.workspace.focus_pane_in_active_tab(pane_id)
        {
            if let Some(prev) = self.workspace.pane(prev_id) {
                prev.notify_focus(false);
            }
            if let Some(next) = self.workspace.pane(pane_id) {
                next.notify_focus(true);
            }
            self.needs_render = true;
        }

        self.handle_pane_mouse(pane_id, event);
    }

    fn handle_pane_mouse(&mut self, pane_id: u32, event: &MouseEvent) {
        let (col, row) = (event.col, event.row);
        let Some(pane) = self.workspace.active_tab_mut().pane_mut(pane_id) else {
            return;
        };

        // 3. Child application virtualization vs Buffer scrolling
        let pane_rect = pane.bound();

        if !event.shift && pane.grid.modes().mouse_reporting() {
            if let Some(sgr_seq) = virtualize_mouse_for_pane(event, pane_rect) {
                let _ = rustix::io::write(&pane.pty.master, sgr_seq.as_bytes());
            }
            return;
        }

        // Child app without mouse: Buffer scrolling support
        match event.kind {
            MouseEventKind::Press(MouseButton::WheelUp) => {
                if pane.grid.is_alternate_screen() {
                    let _ = rustix::io::write(&pane.pty.master, b"\x1bOA\x1bOA\x1bOA");
                } else {
                    pane.scroll_up(5);
                    self.needs_render = true;
                }
            }
            MouseEventKind::Press(MouseButton::WheelDown) => {
                if pane.grid.is_alternate_screen() {
                    let _ = rustix::io::write(&pane.pty.master, b"\x1bOB\x1bOB\x1bOB");
                } else {
                    pane.scroll_down(5);
                    self.needs_render = true;
                }
            }
            MouseEventKind::Press(MouseButton::Left) => {
                pane.begin_selection(col, row);
                self.needs_render = true;
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                pane.extend_selection(col, row);
                self.needs_render = true;
            }
            MouseEventKind::Release(MouseButton::Left) => {
                let copied = pane.finish_selection();
                if copied.is_some() || pane.copy_mode().is_none() {
                    self.needs_render = true;
                }
                if let Some(text) = copied {
                    self.copy_to_clipboard(&text);
                }
            }
            _ => {}
        }
    }

    fn handle_tab_rename_input(&mut self, bytes: &[u8]) {
        match bytes {
            b"\r" | b"\n" => {
                let new_title = match std::mem::take(&mut self.interaction) {
                    InteractionMode::RenamingTab(s) => s,
                    other => {
                        self.interaction = other;
                        String::new()
                    }
                };
                if !new_title.is_empty() {
                    self.workspace.rename_active_tab(new_title);
                    self.tab_bar.mark_dirty();
                    self.update_window_title();
                }
                self.needs_render = true;
            }
            b"\x1b" => {
                self.interaction = InteractionMode::Normal;
                self.needs_render = true;
            }
            b"\x08" | b"\x7f" => {
                if let InteractionMode::RenamingTab(ref mut input) = self.interaction {
                    input.pop();
                }
                self.needs_render = true;
            }
            _ => {
                if bytes.iter().any(|b| *b < 0x20 || *b == 0x7f) {
                    self.needs_render = true;
                    return;
                }
                if let Ok(s) = std::str::from_utf8(bytes) {
                    if let InteractionMode::RenamingTab(ref mut input) = self.interaction {
                        input.push_str(s);
                    }
                    self.needs_render = true;
                }
            }
        }
    }

    fn handle_scrollback_input(&mut self, bytes: &[u8]) {
        self.keys.reset();
        let outcome = match self.workspace.active_pane_mut() {
            Some(pane) => pane.route_copy_input(bytes),
            None => CopyInput::Nothing,
        };
        match outcome {
            CopyInput::Render | CopyInput::Exit => self.needs_render = true,
            CopyInput::CopyAndExit(text) => {
                self.needs_render = true;
                self.copy_to_clipboard(&text);
            }
            CopyInput::Nothing => {}
        }
    }

    fn handle_interaction_input(&mut self, bytes: &[u8]) -> bool {
        match self.interaction {
            InteractionMode::Switcher(ref mut switcher) => {
                match switcher.handle_input(bytes) {
                    SwitcherInput::Render => self.needs_render = true,
                    SwitcherInput::Select(target) => self.select_switcher_target(target),
                    SwitcherInput::Close => self.close_switcher(),
                    SwitcherInput::Swallow => {}
                }
                true
            }
            InteractionMode::RenamingTab(_) => {
                self.keys.reset();
                self.handle_tab_rename_input(bytes);
                true
            }
            InteractionMode::Normal | InteractionMode::DraggingSplit(_) => false,
        }
    }

    fn spawn_split(&mut self, axis: SplitAxis) -> io::Result<()> {
        let (active_w, active_h) = self.active_pane_size();
        let size = axis.second_pane_size(GridSize::new(active_w as usize, active_h as usize));
        let cwd = self.active_pane_cwd();
        if let Ok(pair) = open_pty(size) {
            let tab_id = self.workspace.active_tab().id;
            let new_id = self.workspace.next_pane_id();
            let child_pid = spawn_login_shell(
                pair.slave,
                &self.host.sock_path,
                new_id,
                tab_id,
                cwd.as_deref(),
            )?;
            let _ = self.split_pane(child_pid, axis, pair.master);
        }
        Ok(())
    }

    fn execute_action(&mut self, action: Action) -> io::Result<()> {
        match action {
            Action::SplitVertical => self.spawn_split(SplitAxis::Vertical)?,
            Action::SplitHorizontal => self.spawn_split(SplitAxis::Horizontal)?,
            Action::NewTab => {
                let _ = self.new_tab(None);
            }
            Action::CloseTab => {
                let _ = self.close_tab(self.workspace.active_tab_idx());
            }
            Action::NextTab => self.switch_tab(self.workspace.next_tab_idx()),
            Action::PrevTab => self.switch_tab(self.workspace.prev_tab_idx()),
            Action::ClosePane => {
                let target = self.workspace.active_tab().active_pane_id();
                self.remove_pane(target);
            }
            Action::ForceClosePane => {
                let target = self.workspace.active_tab().active_pane_id();
                self.force_close_pane(target);
            }
            Action::Detach => self.should_exit = true,
            Action::SelectTab(idx) => self.switch_tab(idx as usize),
            Action::FocusNextPane => {
                let was_zoomed = self.workspace.active_tab().zoomed_pane().is_some();
                if let Some((prev_id, next_id)) = self.workspace.focus_next_pane() {
                    self.update_pane_focus(prev_id, next_id);
                    let effect = if was_zoomed {
                        super::session::LayoutEffect::TabGeometry(self.workspace.active_tab_idx())
                    } else {
                        super::session::LayoutEffect::ChromeOnly
                    };
                    self.apply_layout_effect(effect);
                    log::debug!("Switched active pane focus to {next_id}");
                }
            }
            Action::FocusPaneLeft => self.focus_direction(-1, 0),
            Action::FocusPaneRight => self.focus_direction(1, 0),
            Action::FocusPaneUp => self.focus_direction(0, -1),
            Action::FocusPaneDown => self.focus_direction(0, 1),
            Action::ResizePaneLeft => self.resize_pane(ResizeDirection::Left, self.keys.resize_step),
            Action::ResizePaneRight => {
                self.resize_pane(ResizeDirection::Right, self.keys.resize_step);
            }
            Action::ResizePaneUp => self.resize_pane(ResizeDirection::Up, self.keys.resize_step),
            Action::ResizePaneDown => self.resize_pane(ResizeDirection::Down, self.keys.resize_step),
            Action::EnterCopyMode => {
                if let Some(pane) = self.workspace.active_pane_mut() {
                    pane.scroll_up(1);
                    self.needs_render = true;
                }
            }
            Action::ToggleZoom => self.toggle_zoom(),
            Action::PasteBuffer => {
                if !self.clipboard.is_empty() {
                    let content = self.clipboard.text().as_bytes().to_vec();
                    self.deliver_paste(&content);
                }
            }
            Action::RenameTab => {
                self.interaction = InteractionMode::RenamingTab(String::new());
                self.needs_render = true;
            }
            Action::ChooseTree => self.open_switcher(),
            Action::Redraw => self.redraw(),
            Action::StashPane => {
                let _ = self.stash_pane();
            }
            Action::ToggleSplit => {
                let _ = self.flip_split();
            }
            Action::SwapPane => {
                let _ = self.swap_pane();
            }
            Action::SendLiteral(b) => {
                let pane_id = self.workspace.active_tab().active_pane_id();
                self.write_to_pane(pane_id, &[b]);
            }
        }
        Ok(())
    }

    fn write_active_pane(&mut self, bytes: &[u8]) {
        if let Some((pane_id, cursor_key_mode)) = self
            .workspace
            .active_pane()
            .map(|p| (p.id, p.grid.modes().cursor_key_mode()))
        {
            let adjusted = rewrite_decckm_keys(bytes, cursor_key_mode);
            self.write_to_pane(pane_id, &adjusted);
        }
    }

    /// Processes a raw stdin read chunk: paste framing, mouse, modal/scrollback, keybindings, and PTY pass-through.
    ///
    /// # Errors
    /// Returns an `io::Error` if a spawned split shell fails.
    pub fn handle_stdin(&mut self, raw: &[u8]) -> io::Result<()> {
        log::trace!("stdin read {} bytes: {:?}", raw.len(), raw);
        let now = std::time::Instant::now();
        self.last_input_at = Some(now);
        self.scheduler
            .on_stdin(raw.len(), self.paste.in_paste(), now);

        let rewritten: Vec<u8>;
        let bytes: &[u8] = match self.ingest_stdin(raw) {
            Some(v) => {
                if v.is_empty() {
                    return Ok(());
                }
                rewritten = v;
                &rewritten
            }
            None => raw,
        };

        if bytes.starts_with(b"\x1b[<") {
            if let Some((mouse_evt, _)) = parse_sgr_mouse(bytes) {
                self.handle_mouse(&mouse_evt);
            }
            return Ok(());
        }

        if self.handle_interaction_input(bytes) {
            return Ok(());
        }

        let is_scrolled = self
            .workspace
            .active_pane()
            .is_some_and(super::pane::Pane::is_scrolled_back);

        if !is_scrolled && self.keys.is_idle() && !self.keys.touches_root(bytes) {
            self.write_active_pane(bytes);
            return Ok(());
        }

        if is_scrolled {
            self.handle_scrollback_input(bytes);
            return Ok(());
        }

        let mut pass_buf: Vec<u8> = Vec::with_capacity(bytes.len());
        let mut exec_actions: Vec<Action> = Vec::new();
        for &byte in bytes {
            self.keys.process_byte(byte, |ev| match ev {
                InputEvent::PassThrough(b) => pass_buf.push(b),
                InputEvent::Execute(a) => exec_actions.push(a),
            });
        }
        if !pass_buf.is_empty() {
            self.write_active_pane(&pass_buf);
        }

        for action in exec_actions {
            self.execute_action(action)?;
        }
        Ok(())
    }

}
