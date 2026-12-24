use super::*;
use calloop::EventLoop;
use rstest::{fixture, rstest};
use std::os::fd::OwnedFd;

struct TestSession {
    _event_loop: EventLoop<'static, Session>,
    session: Session,
    stdout_r: OwnedFd,
    _keep_fds: Vec<OwnedFd>,
}

impl TestSession {
    fn new(cols: u16, rows: u16) -> Self {
        let event_loop: EventLoop<Session> = EventLoop::try_new().unwrap();
        let (stdout_r, stdout_w) =
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let session = Session::new(event_loop.handle(), stdout_w, cols, rows, String::new());
        Self {
            _event_loop: event_loop,
            session,
            stdout_r,
            _keep_fds: Vec::new(),
        }
    }

    fn add_pane(&mut self, pid: u32, viewport: Viewport) -> u32 {
        let (r, w) = rustix::pipe::pipe().unwrap();
        self._keep_fds.push(r);
        self.session.add_pane(pid, w, viewport).unwrap()
    }

    fn split_pane(&mut self, pid: u32, axis: SplitAxis) -> u32 {
        let (r, w) = rustix::pipe::pipe().unwrap();
        self._keep_fds.push(r);
        self.session.split_pane(pid, axis, w).unwrap()
    }

    fn add_pane_nb_write(&mut self, pid: u32, viewport: Viewport) -> (u32, OwnedFd) {
        let (r, w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let pane_id = self.session.add_pane(pid, w, viewport).unwrap();
        (pane_id, r)
    }

    fn split_pane_nb_write(&mut self, pid: u32, axis: SplitAxis) -> (u32, OwnedFd) {
        let (r, w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let pane_id = self.session.split_pane(pid, axis, w).unwrap();
        (pane_id, r)
    }

    fn add_nb_pane(&mut self, pid: u32) -> u32 {
        let (pane_id, w) = self.add_nb_pane_with_write(pid);
        self._keep_fds.push(w);
        pane_id
    }

    fn add_nb_pane_with_write(&mut self, pid: u32) -> (u32, OwnedFd) {
        let (r, w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let pane_id = self
            .session
            .add_pane(pid, r, Viewport::new(0, 1, 80, 23))
            .unwrap();
        (pane_id, w)
    }

    fn split_nb_pane(&mut self, pid: u32, axis: SplitAxis) -> u32 {
        let (r, w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        self._keep_fds.push(w);
        self.session.split_pane(pid, axis, r).unwrap()
    }
}

#[fixture]
fn session(#[default(120)] cols: u16, #[default(40)] rows: u16) -> TestSession {
    TestSession::new(cols, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::copy_mode::{BufferPos, Selection};
    use crate::input::mouse::{MouseButton, MouseEvent, MouseEventKind};
    use crate::ui::switcher::PaneSwitcherTarget;
    use rustix::pipe::pipe;

    #[rstest]
    fn test_mouse_wheel_buffer_scrolling(mut session: TestSession) {
        let pane_id = session.add_pane(0, Viewport::new(0, 1, 120, 39));
        let session = &mut session.session;

        // Populate pane buffer with 50 lines of history
        {
            let active_tab = session.workspace.active_tab_mut();
            let pane = active_tab.pane_mut(pane_id).unwrap();
            for i in 0..50u32 {
                let mut line = vec![TerminalCell::default(); 120];
                line[0].codepoint = u32::from(b'A') + (i % 26);
                pane.buffer_mut().append_line(&line);
            }
            assert_eq!(pane.viewport().scroll_offset(), 0);
            assert!(pane.copy_mode().is_none());
        }

        // 1. Mouse Wheel Up at col=20, row=10 (inside pane)
        let wheel_up = MouseEvent {
            kind: MouseEventKind::Press(MouseButton::WheelUp),
            col: 20,
            row: 10, shift: false
        };
        session.handle_mouse(&wheel_up);

        {
            let active_tab = session.workspace.active_tab();
            let pane = active_tab.pane(pane_id).unwrap();
            assert_eq!(pane.viewport().scroll_offset(), 5);
            assert!(pane.copy_mode().is_some());
        }

        // 2. Mouse Wheel Up again
        session.handle_mouse(&wheel_up);
        {
            let active_tab = session.workspace.active_tab();
            let pane = active_tab.pane(pane_id).unwrap();
            assert_eq!(pane.viewport().scroll_offset(), 10);
        }

        // 3. Mouse Wheel Down at col=20, row=10
        let wheel_down = MouseEvent {
            kind: MouseEventKind::Press(MouseButton::WheelDown),
            col: 20,
            row: 10, shift: false
        };
        session.handle_mouse(&wheel_down);
        {
            let active_tab = session.workspace.active_tab();
            let pane = active_tab.pane(pane_id).unwrap();
            assert_eq!(pane.viewport().scroll_offset(), 5);
        }

        // 4. Mouse Wheel Down back to 0 -> returns to live view and exits copy mode
        session.handle_mouse(&wheel_down);
        {
            let active_tab = session.workspace.active_tab();
            let pane = active_tab.pane(pane_id).unwrap();
            assert_eq!(pane.viewport().scroll_offset(), 0);
            assert!(pane.copy_mode().is_none());
        }
    }

    #[rstest]
    fn test_mouse_tabbar_interaction(mut session: TestSession) {
        let session = &mut session.session;
        let _ = session.dispatch_command("new-tab Second");
        assert_eq!(session.workspace.tab_count(), 2);
        assert_eq!(session.workspace.active_tab_idx(), 1); // new-tab activates the new tab

        // WheelUp on Tab Bar row switches back to previous tab (Tab 0)
        let tab_row_1based = session.tab_bar.row(session.screen_rows) + 1;
        let wheel_up_tab = MouseEvent {
            kind: MouseEventKind::Press(MouseButton::WheelUp),
            col: 10,
            row: tab_row_1based,
            shift: false,
        };
        session.handle_mouse(&wheel_up_tab);
        assert_eq!(session.workspace.active_tab_idx(), 0);

        // WheelDown on Tab Bar row switches to next tab (Tab 1)
        let wheel_down_tab = MouseEvent {
            kind: MouseEventKind::Press(MouseButton::WheelDown),
            col: 10,
            row: tab_row_1based,
            shift: false,
        };
        session.handle_mouse(&wheel_down_tab);
        assert_eq!(session.workspace.active_tab_idx(), 1);
    }

    #[rstest]
    fn test_session_resize_propagation(#[with(80, 24)] mut session: TestSession) {
        let pane_id = session.add_pane(0, Viewport::new(0, 1, 80, 23));
        let session = &mut session.session;

        // Host window resized to 140x50
        session.handle_resize(140, 50);

        assert_eq!(session.screen_cols, 140);
        assert_eq!(session.screen_rows, 50);

        let active_tab = session.workspace.active_tab();
        let pane = active_tab.pane(pane_id).unwrap();
        assert_eq!(pane.viewport().bound().width, 140);
        assert_eq!(pane.viewport().bound().height, 49); // 50 - 1 (tab bar)
    }

    #[rstest]
    fn test_multipane_content_margins_and_cursor_bounds(mut session: TestSession) {
        let pane1_id = session.add_pane(0, Viewport::new(0, 0, 120, 39));

        // Initially single pane: content fills full viewport
        {
            let active_tab = session.session.workspace.active_tab();
            let pane1 = active_tab.pane(pane1_id).unwrap();
            let rect = pane1.bound();
            assert_eq!(rect.width, 120);
            assert_eq!(rect.height, 39);
            assert_eq!((rect.x, rect.y), (0, 0));
        }

        // Split vertically with second pane (tmux style: side-by-side with single divider)
        let pane2_id = session.split_pane(0, SplitAxis::Vertical);
        let session = &session.session;

        {
            let active_tab = session.workspace.active_tab();
            assert_eq!(active_tab.pane_count(), 2);
            let pane1 = active_tab.pane(pane1_id).unwrap();
            let pane2 = active_tab.pane(pane2_id).unwrap();

            // Tmux style: panes fill their entire viewport edge-to-edge without box insets
            let rect1 = pane1.bound();
            let rect2 = pane2.bound();

            assert_eq!(rect1.width, pane1.viewport().bound().width);
            assert_eq!(rect1.height, pane1.viewport().bound().height);
            assert_eq!(pane1.grid.width(), rect1.width as usize);
            assert_eq!(pane1.grid.height(), rect1.height as usize);

            assert_eq!(rect2.width, pane2.viewport().bound().width);
            assert_eq!(rect2.height, pane2.viewport().bound().height);
            assert_eq!(pane2.grid.width(), rect2.width as usize);
            assert_eq!(pane2.grid.height(), rect2.height as usize);

            // Origins are exactly at viewport origin without 1-cell box margin insets
            assert_eq!((rect1.x, rect1.y), (pane1.viewport().bound().x, pane1.viewport().bound().y));
            assert_eq!((rect2.x, rect2.y), (pane2.viewport().bound().x, pane2.viewport().bound().y));

            // Sum of widths plus single divider column must equal original 120
            assert_eq!(pane1.viewport().bound().width + 1 + pane2.viewport().bound().width, 120);
            assert_eq!(pane1.viewport().bound().height, 39);
            assert_eq!(pane2.viewport().bound().height, 39);
        }
    }

    #[rstest]
    fn test_split_and_vsplit_sizing_and_dividers(mut session: TestSession) {
        let pane1_id = session.add_pane(0, Viewport::new(0, 0, 120, 39));

        // 1. Vertical split (vsplit: Left & Right)
        let pane2_id = session.split_pane(0, SplitAxis::Vertical);

        {
            let active_tab = session.session.workspace.active_tab();
            let p1 = active_tab.pane(pane1_id).unwrap();
            let p2 = active_tab.pane(pane2_id).unwrap();

            // Total width 120: 60 (left at x=0..60) + 1 (divider at x=60) + 59 (right at x=61..120)
            assert_eq!(p1.viewport().bound().x, 0);
            assert_eq!(p1.viewport().bound().width, 60);
            assert_eq!(p1.viewport().bound().height, 39);

            assert_eq!(p2.viewport().bound().x, 61);
            assert_eq!(p2.viewport().bound().width, 59);
            assert_eq!(p2.viewport().bound().height, 39);
        }

        // Render frame and verify divider at column 60
        session.session.render_frame().unwrap();
        for r in 0..39 {
            let border_active = session.session.theme.border_active;
            let row = session.session.compositor.front_row_mut(r);
            assert_eq!(row[60].codepoint, '│' as u32);
            assert_eq!(
                row[60].fg_color, border_active,
                "col 60 must carry the divider line color on row {r}"
            );
            // Screen edges are not part of any line.
            assert_ne!(row[0].fg_color, border_active);
            assert_ne!(row[119].fg_color, border_active);
        }

        // 2. Horizontal split (split: Top & Bottom on active pane 2)
        let pane3_id = session.split_pane(0, SplitAxis::Horizontal);
        let session = &mut session.session;

        {
            let active_tab = session.workspace.active_tab();
            let p1 = active_tab.pane(pane1_id).unwrap();
            let p2 = active_tab.pane(pane2_id).unwrap();
            let p3 = active_tab.pane(pane3_id).unwrap();

            // Left pane remains 60x39
            assert_eq!(p1.viewport().bound().x, 0);
            assert_eq!(p1.viewport().bound().width, 60);
            assert_eq!(p1.viewport().bound().height, 39);

            // Right side (width 59, height 39) is split horizontally into 19 (top) + 1 (divider at y=19) + 19 (bottom at y=20)
            assert_eq!(p2.viewport().bound().x, 61);
            assert_eq!(p2.viewport().bound().y, 0);
            assert_eq!(p2.viewport().bound().width, 59);
            assert_eq!(p2.viewport().bound().height, 19);

            assert_eq!(p3.viewport().bound().x, 61);
            assert_eq!(p3.viewport().bound().y, 20);
            assert_eq!(p3.viewport().bound().width, 59);
            assert_eq!(p3.viewport().bound().height, 19);
        }

        // Render frame and verify dividers and intersection
        session.render_frame().unwrap();
        let border_active = session.theme.border_active;
        // Horizontal divider across pane 2 and 3
        let row19 = session.compositor.front_row_mut(19);
        for (c, cell) in row19.iter().enumerate().take(120).skip(61) {
            assert_eq!(
                cell.codepoint, '─' as u32,
                "Col {c} on row 19 must be a horizontal divider glyph"
            );
            assert_eq!(cell.fg_color, border_active);
        }
        // Vertical divider still present at col 60
        let row10 = session.compositor.front_row_mut(10);
        assert_eq!(row10[60].codepoint, '│' as u32);
        assert_eq!(row10[60].fg_color, border_active);
    }

    #[rstest]
    fn test_resize_before_and_after_panel_split(#[with(80, 24)] mut session: TestSession) {
        // 1. Initial window launched with fallback dimensions (80x24)
        let pane1_id = session.add_pane(0, Viewport::new(0, 0, 80, 23));

        // 2. Terminal emulator window configures and resizes to 160x50 (like foot Wayland mapping)
        session.session.handle_resize(160, 50);

        // Verify single pane expanded to 160x49
        {
            let active_tab = session.session.workspace.active_tab();
            let p1 = active_tab.pane(pane1_id).unwrap();
            assert_eq!(p1.viewport().bound().width, 160);
            assert_eq!(p1.viewport().bound().height, 49);
            assert_eq!(p1.grid.width(), 160);
            assert_eq!(p1.grid.height(), 49);
        }

        // 3. Now split vertically: MUST use updated 160 width, NOT old 80 width!
        let pane2_id = session.split_pane(0, SplitAxis::Vertical);

        {
            let active_tab = session.session.workspace.active_tab();
            let p1 = active_tab.pane(pane1_id).unwrap();
            let p2 = active_tab.pane(pane2_id).unwrap();

            // 160 total width: 80 (left) + 1 (divider at x=80) + 79 (right at x=81)
            assert_eq!(
                p1.viewport().bound().width, 80,
                "Pane 1 must use the 160-width geometry, not old 80"
            );
            assert_eq!(
                p2.viewport().bound().width, 79,
                "Pane 2 must use the 160-width geometry, not old 80"
            );
            assert_eq!(p1.viewport().bound().height, 49);
            assert_eq!(p2.viewport().bound().height, 49);

            assert_eq!(p1.grid.width(), 80);
            assert_eq!(p2.grid.width(), 79);
            assert_eq!(p1.grid.height(), 49);
            assert_eq!(p2.grid.height(), 49);
        }

        // 4. Resize again while split: 200x60
        session.session.handle_resize(200, 60);

        {
            let active_tab = session.session.workspace.active_tab();
            let p1 = active_tab.pane(pane1_id).unwrap();
            let p2 = active_tab.pane(pane2_id).unwrap();

            // 200 total width: 100 + 1 + 99
            assert_eq!(p1.viewport().bound().width, 100);
            assert_eq!(p2.viewport().bound().width, 99);
            assert_eq!(p1.viewport().bound().height, 59);
            assert_eq!(p2.viewport().bound().height, 59);

            assert_eq!(p1.grid.width(), 100);
            assert_eq!(p2.grid.width(), 99);
            assert_eq!(p1.grid.height(), 59);
            assert_eq!(p2.grid.height(), 59);
        }

        // 5. Horizontal split on active pane: MUST use updated 59 height, NOT old 49 or 23!
        let pane3_id = session.split_pane(0, SplitAxis::Horizontal);

        {
            let active_tab = session.session.workspace.active_tab();
            let p2 = active_tab.pane(pane2_id).unwrap();
            let p3 = active_tab.pane(pane3_id).unwrap();

            // Height 59: 29 (top) + 1 (divider at y=29) + 29 (bottom at y=30)
            assert_eq!(p2.viewport().bound().height, 29);
            assert_eq!(p3.viewport().bound().height, 29);
            assert_eq!(p2.grid.height(), 29);
            assert_eq!(p3.grid.height(), 29);
        }
    }

    #[rstest]
    fn test_pane_switcher_ui_workflow(mut session: TestSession) {
        // Tab 1: Pane 1 and Pane 2 (split)
        let p1 = session.add_pane(0, Viewport::new(0, 0, 120, 39));
        let p2 = session.split_pane(0, SplitAxis::Vertical);

        // Tab 2: Pane 3
        let _t2 = session.session.new_tab(Some("logs")).unwrap();
        let p3 = session.add_pane(0, Viewport::new(0, 0, 120, 39));
        let session = &mut session.session;

        // Currently on Tab 2, Pane 3
        assert_eq!(session.workspace.active_tab_idx(), 1);
        assert_eq!(session.workspace.tabs()[1].active_pane_id(), p3);

        // Open Choose Tree
        session.open_switcher();
        assert!(session.interaction.is_switcher());

        let tree = session.interaction.switcher().unwrap();
        let entries = tree.entries();
        // Expect 2 tabs + 3 panes = 5 entries
        assert_eq!(entries.len(), 5);

        // Tab 0 is entry 0
        assert_eq!(entries[0].target(), PaneSwitcherTarget::Tab { tab_idx: 0 });
        // Tab 0 Pane 1 is entry 1
        assert_eq!(
            entries[1].target(),
            PaneSwitcherTarget::Pane {
                tab_idx: 0,
                pane_id: p1
            }
        );
        // Tab 0 Pane 2 is entry 2
        assert_eq!(
            entries[2].target(),
            PaneSwitcherTarget::Pane {
                tab_idx: 0,
                pane_id: p2
            }
        );
        // Tab 1 is entry 3
        assert_eq!(entries[3].target(), PaneSwitcherTarget::Tab { tab_idx: 1 });
        // Tab 1 Pane 3 is entry 4
        assert_eq!(
            entries[4].target(),
            PaneSwitcherTarget::Pane {
                tab_idx: 1,
                pane_id: p3
            }
        );

        // Initial selected entry should be active pane p3 (entry 4)
        assert_eq!(tree.selected_idx(), 4);

        // Render frame with choose-tree open
        assert!(session.render_frame().is_ok());

        // Switch selection to Tab 0 Pane 1 (entry 1) and apply
        session.select_switcher_target(PaneSwitcherTarget::Pane {
            tab_idx: 0,
            pane_id: p1,
        });

        // Verify choose-tree closed and focus switched
        assert!(!session.interaction.is_switcher());
        assert_eq!(session.workspace.active_tab_idx(), 0);
        assert_eq!(session.workspace.tabs()[0].active_pane_id(), p1);
    }

    #[rstest]
    fn test_control_command_focus_and_tree(mut session: TestSession) {
        // Tab 1 (id 1): Pane 1, split into Pane 2
        let p1 = session.add_pane(0, Viewport::new(0, 0, 120, 39));
        let p2 = session.split_pane(0, SplitAxis::Vertical);

        // Tab 2 (id 2, title "metrics"): Pane 3
        let _ = session.session.new_tab(Some("metrics")).unwrap();
        let p3 = session.add_pane(0, Viewport::new(0, 0, 120, 39));
        let session = &mut session.session;

        assert_eq!(session.workspace.active_tab_idx(), 1);
        assert_eq!(session.workspace.tabs()[1].active_pane_id(), p3);

        // 1. Cross-tab focus pane by ID via "focus <pane_id>"
        let res = session.dispatch_command(&format!("focus {p1}"));
        assert!(res.contains(r#"status":"ok"#), "Result was: {res}");
        assert_eq!(session.workspace.active_tab_idx(), 0, "Should have switched to Tab 0");
        assert_eq!(
            session.workspace.tabs()[0].active_pane_id(), p1,
            "Should have focused Pane 1"
        );

        // 2. Focus pane in current tab via "focus-pane <pane_id>"
        let res = session.dispatch_command(&format!("focus-pane {p2}"));
        assert!(res.contains(r#"status":"ok"#));
        assert_eq!(session.workspace.active_tab_idx(), 0);
        assert_eq!(session.workspace.tabs()[0].active_pane_id(), p2);

        // 3. Focus tab by title via "focus metrics"
        let res = session.dispatch_command("focus metrics");
        assert!(res.contains(r#"status":"ok"#));
        assert_eq!(session.workspace.active_tab_idx(), 1);

        // 4. Test "list-tree" returns JSON containing both tabs and all 3 panes
        let tree_res = session.dispatch_command("list-tree");
        assert!(tree_res.contains(r#""tree":[{"#));
        assert!(tree_res.contains(r#""title":"metrics"#));
        assert!(tree_res.contains(&format!(r#""id":{p1}"#)));
        assert!(tree_res.contains(&format!(r#""id":{p2}"#)));
        assert!(tree_res.contains(&format!(r#""id":{p3}"#)));

        // 5. Test "list-panes -a" lists all 3 panes across both tabs
        let all_panes_res = session.dispatch_command("list-panes -a");
        assert!(all_panes_res.contains(&format!(r#""id":{p1}"#)));
        assert!(all_panes_res.contains(&format!(r#""id":{p2}"#)));
        assert!(all_panes_res.contains(&format!(r#""id":{p3}"#)));

        // 6. Test "choose-tree" command opens the modal overlay
        let ct_res = session.dispatch_command("choose-tree");
        assert!(ct_res.contains(r#""status":"ok"#));
        assert!(session.interaction.is_switcher());
    }

    #[rstest]
    fn test_multipane_tab_switch_and_damage_invalidation(#[with(100, 30)] mut session: TestSession) {
        // Tab 0: Split into Pane 1 (left) and Pane 2 (right)
        let p1 = session.add_pane(0, Viewport::new(0, 0, 100, 29));
        let p2 = session.split_pane(0, SplitAxis::Vertical);

        // Fill Pane 1 with 'A' and Pane 2 with 'B'
        if let Some(pane1) = session.session.workspace.tab_mut(0).unwrap().pane_mut(p1) {
            for r in 0..pane1.grid.height() {
                for cell in pane1.grid.row_cells_mut(r) {
                    *cell = TerminalCell::new('A', 0xFFFF_FFFF, 0x0000_0000);
                }
            }
        }
        if let Some(pane2) = session.session.workspace.tab_mut(0).unwrap().pane_mut(p2) {
            for r in 0..pane2.grid.height() {
                for cell in pane2.grid.row_cells_mut(r) {
                    *cell = TerminalCell::new('B', 0xFFFF_FFFF, 0x0000_0000);
                }
            }
        }

        // Tab 1: Pane 3
        let _t2 = session.session.new_tab(Some("tab2")).unwrap();
        let _p3 = session.add_pane(0, Viewport::new(0, 0, 100, 29));
        let session = &mut session.session;

        // Currently on Tab 1
        assert_eq!(session.workspace.active_tab_idx(), 1);
        assert!(session.render_frame().is_ok());

        // Switch back to Tab 0
        session.switch_tab(0);
        assert_eq!(session.workspace.active_tab_idx(), 0);

        // Verify that damage was marked for BOTH panes in Tab 0
        {
            let tab0 = &session.workspace.tabs()[0];
            assert!(
                !tab0.panes()[&p1].viewport().damage().is_empty(),
                "Pane 1 damage should be marked"
            );
            assert!(
                !tab0.panes()[&p2].viewport().damage().is_empty(),
                "Pane 2 damage should be marked"
            );
        }

        // Render frame for Tab 0
        assert!(session.render_frame().is_ok());

        // Check composite front buffer:
        // Left pane region should contain 'A', right pane region should contain 'B'
        let tab0 = &session.workspace.tabs()[0];
        let row5 = session.compositor.front_row(5);
        let pane1_x = tab0.panes()[&p1].viewport().bound().x as usize;
        let pane2_x = tab0.panes()[&p2].viewport().bound().x as usize;

        assert_eq!(
            row5[pane1_x].codepoint, 'A' as u32,
            "Pane 1 cell must be 'A', not blank"
        );
        assert_eq!(
            row5[pane2_x].codepoint, 'B' as u32,
            "Pane 2 cell must be 'B', not blank"
        );
    }

    #[rstest]
    fn test_extract_selected_text_live_and_scrollback() {
        let (pty_r, pty_w) = pipe().unwrap();
        let _keep_pty_alive = pty_r;
        let mut pane = Pane::new(1, 0, pty_w, Viewport::new(0, 0, 80, 24), 1000).unwrap();

        // Write "hello world" into row 0
        for (i, ch) in "hello world".chars().enumerate() {
            pane.grid.row_cells_mut(0)[i] = TerminalCell::new(ch, 0xFFFF_FFFF, 0x0000_0000);
        }
        // Write "foo bar baz" into row 1
        for (i, ch) in "foo bar baz".chars().enumerate() {
            pane.grid.row_cells_mut(1)[i] = TerminalCell::new(ch, 0xFFFF_FFFF, 0x0000_0000);
        }

        // Live selection (scroll_offset == 0)
        let single_line = pane.selected_text(Selection::new(BufferPos::new(0, 0), BufferPos::new(4, 0)));
        assert_eq!(single_line, "hello");

        let multi_line = pane.selected_text(Selection::new(BufferPos::new(6, 0), BufferPos::new(6, 1)));
        assert_eq!(multi_line, "world\nfoo bar");

        // Now test scrollback (scroll_offset > 0)
        let mut line0 = vec![TerminalCell::default(); 80];
        for (i, ch) in "scrollback line 0".chars().enumerate() {
            line0[i] = TerminalCell::new(ch, 0xFFFF_FFFF, 0x0000_0000);
        }
        let mut line1 = vec![TerminalCell::default(); 80];
        for (i, ch) in "scrollback line 1".chars().enumerate() {
            line1[i] = TerminalCell::new(ch, 0xFFFF_FFFF, 0x0000_0000);
        }
        pane.buffer_mut().append_line(&line0);
        pane.buffer_mut().append_line(&line1);
        pane.scroll_to(2); // scroll back 2 lines

        // line_idx = head (2) - (vh (24) + scroll_offset (2)) + row ...
        // Let's scroll such that start_line maps to line 0:
        // head = 2. max_scroll = 2.
        // If scroll_offset = 2, start_line = 0. row 0 -> line 0, row 1 -> line 1.
        let scroll_text = pane.selected_text(Selection::new(BufferPos::new(0, 0), BufferPos::new(9, 0)));
        assert_eq!(scroll_text, "scrollback");
    }

    #[rstest]
    fn test_mouse_drag_selection_and_copy(#[with(80, 24)] mut session: TestSession) {
        let pane_id = session.add_pane(0, Viewport::new(0, 1, 80, 23));
        let session = &mut session.session;

        // Write "rust-musl-static" into row 0
        {
            let active_tab = session.workspace.active_tab_mut();
            let pane = active_tab.pane_mut(pane_id).unwrap();
            for (i, ch) in "rust-musl-static".chars().enumerate() {
                pane.grid.row_cells_mut(0)[i] = TerminalCell::new(ch, 0xFFFF_FFFF, 0x0000_0000);
            }
        }

        // Mouse Press at col=1, row=2 (1-based: col=1 is index 0, row=2 is viewport.y (1) + 1 = row 0)
        session.handle_mouse(&MouseEvent {
            kind: MouseEventKind::Press(MouseButton::Left),
            col: 1,
            row: 2, shift: false
        });

        // Mouse Drag to col=9, row=2 ("rust-musl")
        session.handle_mouse(&MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            col: 9,
            row: 2, shift: false
        });

        // Verify visual highlight during drag
        assert!(session.render_frame().is_ok());
        let row1 = session.compositor.front_row(1); // row 0 in pane is row 1 on screen
        assert_eq!(row1[0].bg_color, session.theme.selection_bg);
        assert_eq!(row1[8].bg_color, session.theme.selection_bg);

        // Mouse Release
        session.handle_mouse(&MouseEvent {
            kind: MouseEventKind::Release(MouseButton::Left),
            col: 9,
            row: 2, shift: false
        });

        assert_eq!(session.clipboard.text(), "rust-musl");
    }

    #[rstest]
    fn test_mouse_drag_selection_when_scrolled(#[with(80, 24)] mut session: TestSession) {
        let pane_id = session.add_pane(0, Viewport::new(0, 1, 80, 23));
        let session = &mut session.session;

        // Populate pane buffer with 60 lines of history
        {
            let active_tab = session.workspace.active_tab_mut();
            let pane = active_tab.pane_mut(pane_id).unwrap();
            for i in 0..60 {
                let mut line = vec![TerminalCell::default(); 80];
                let text = format!("history line {i:02}");
                for (ci, ch) in text.chars().enumerate() {
                    line[ci] = TerminalCell::new(ch, 0xFFFF_FFFF, 0x0000_0000);
                }
                pane.buffer_mut().append_line(&line);
            }
        }

        // Scroll up by 10 lines
        {
            let active_tab = session.workspace.active_tab_mut();
            let pane = active_tab.pane_mut(pane_id).unwrap();
            pane.scroll_up(10);
            assert_eq!(pane.viewport().scroll_offset(), 10);
        }

        // Mouse Press at col=1, row=5 (local_col=0, local_row=3, since pane_cy=1 and col/row are 1-based)
        session.handle_mouse(&MouseEvent {
            kind: MouseEventKind::Press(MouseButton::Left),
            col: 1,
            row: 5, shift: false
        });

        // Verify anchor stores the absolute buffer line index (line 30)
        {
            let active_tab = session.workspace.active_tab();
            let pane = active_tab.pane(pane_id).unwrap();
            let cm = pane.copy_mode().unwrap();
            assert_eq!(cm.cursor(), crate::layout::bsp::GridPos::new(0, 3));
            assert_eq!(
                cm.anchor(),
                Some(BufferPos::new(0, 53)),
                "Anchor must store the absolute buffer line index"
            );
        }

        // Mouse Drag to col=12, row=5 ("history line")
        session.handle_mouse(&MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            col: 12,
            row: 5, shift: false
        });

        // Verify visual highlight is on row 4 of the screen (1-based row 5 is index 4 in compositor)
        assert!(session.render_frame().is_ok());
        let row4 = session.compositor.front_row(4);
        assert_eq!(row4[0].bg_color, session.theme.selection_bg);
        assert_eq!(row4[11].bg_color, session.theme.selection_bg);

        // Mouse Release copies the selected text
        session.handle_mouse(&MouseEvent {
            kind: MouseEventKind::Release(MouseButton::Left),
            col: 12,
            row: 5, shift: false
        });

        assert_eq!(session.clipboard.text(), "history line");
    }

    #[rstest]
    fn test_mouse_drag_cross_window_scrolling_selection(#[with(80, 24)] mut session: TestSession) {
        let pane_id = session.add_pane(0, Viewport::new(0, 1, 80, 23));
        let session = &mut session.session;

        // Populate pane buffer with 100 lines of history
        {
            let active_tab = session.workspace.active_tab_mut();
            let pane = active_tab.pane_mut(pane_id).unwrap();
            for i in 0..100 {
                let mut line = vec![TerminalCell::default(); 80];
                let text = format!("long history line {i:03}");
                for (ci, ch) in text.chars().enumerate() {
                    line[ci] = TerminalCell::new(ch, 0xFFFF_FFFF, 0x0000_0000);
                }
                pane.buffer_mut().append_line(&line);
            }
        }

        // 1. Mouse Press at col=1, row=15 while on live screen (scroll_offset == 0)
        // Row 15 corresponds to live grid row 13 (pane_cy=1, col/row 1-based)
        session.handle_mouse(&MouseEvent {
            kind: MouseEventKind::Press(MouseButton::Left),
            col: 1,
            row: 15, shift: false
        });

        // 2. Drag to the top border (row=1) multiple times to auto-scroll up into history
        // Each drag at top border scrolls up by 1 line
        for _ in 0..30 {
            session.handle_mouse(&MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                col: 1,
                row: 1, // top border -> auto-scrolls up
                shift: false,
            });
        }

        // Verify that pane has scrolled up by 30 lines
        {
            let active_tab = session.workspace.active_tab();
            let pane = active_tab.pane(pane_id).unwrap();
            assert_eq!(pane.viewport().scroll_offset(), 30);
            let cm = pane.copy_mode().unwrap();
            // Anchor must still be locked to line 100 + 13 = 113!
            assert_eq!(cm.anchor(), Some(BufferPos::new(0, 113)));
        }

        // 3. User releases mouse button at col=21, row=2 (top row of scrolled viewport)
        session.handle_mouse(&MouseEvent {
            kind: MouseEventKind::Release(MouseButton::Left),
            col: 21,
            row: 2, shift: false
        });

        // The copied text must span across multiple screens from line 47 up to line 113!
        let lines: Vec<&str> = session.clipboard.text().lines().collect();
        assert!(
            lines.len() >= 30,
            "Selection must span across scrolled history (actual lines: {})",
            lines.len()
        );
        assert!(lines.first().unwrap().contains("long history line"));
    }

    #[rstest]
    fn test_split_resize_via_keybinding_and_mouse_drag(mut session: TestSession) {
        let p1 = session.add_pane(0, Viewport::new(0, 0, 120, 39));
        let p2 = session.split_pane(0, SplitAxis::Vertical);
        let session = &mut session.session;

        // Initially: Pane 1 has width 60, Pane 2 has width 59, divider at col 60 (1-based col 61)
        {
            let tab = &session.workspace.tabs()[0];
            assert_eq!(tab.pane(p1).unwrap().viewport().bound().width, 60);
            assert_eq!(tab.pane(p2).unwrap().viewport().bound().width, 59);
        }

        // 1. Keybinding resize: Resize right by 10 columns
        session.resize_pane(ResizeDirection::Right, 10);
        {
            let tab = &session.workspace.tabs()[0];
            assert_eq!(tab.pane(p1).unwrap().viewport().bound().width, 70);
            assert_eq!(tab.pane(p2).unwrap().viewport().bound().width, 49);
            assert_eq!(tab.pane(p2).unwrap().viewport().bound().x, 71);
        }

        // 2. Keybinding resize: Resize left by 20 columns
        session.resize_pane(ResizeDirection::Left, 20);
        {
            let tab = &session.workspace.tabs()[0];
            assert_eq!(tab.pane(p1).unwrap().viewport().bound().width, 50);
            assert_eq!(tab.pane(p2).unwrap().viewport().bound().width, 69);
            assert_eq!(tab.pane(p2).unwrap().viewport().bound().x, 51);
        }

        // 3. Mouse border dragging: Divider is at col 50 (1-based col 51)
        // Click on the divider line
        session.handle_mouse(&MouseEvent {
            kind: MouseEventKind::Press(MouseButton::Left),
            col: 51,
            row: 10, shift: false
        });
        assert!(
            matches!(session.interaction, InteractionMode::DraggingSplit(_)),
            "Mouse press on divider must initiate split_drag"
        );

        // Drag divider to 1-based col 81 (target_w = 80)
        session.handle_mouse(&MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            col: 81,
            row: 10, shift: false
        });
        {
            let tab = &session.workspace.tabs()[0];
            assert_eq!(tab.pane(p1).unwrap().viewport().bound().width, 80);
            assert_eq!(tab.pane(p2).unwrap().viewport().bound().width, 39);
            assert_eq!(tab.pane(p2).unwrap().viewport().bound().x, 81);
        }

        // Release mouse button
        session.handle_mouse(&MouseEvent {
            kind: MouseEventKind::Release(MouseButton::Left),
            col: 81,
            row: 10, shift: false
        });
        assert!(
            matches!(session.interaction, InteractionMode::Normal),
            "Mouse release must clear split_drag"
        );
    }

    #[rstest]
    fn test_focus_direction_navigation(mut session: TestSession) {
        let p1 = session.add_pane(0, Viewport::new(0, 0, 120, 39));

        // Split vertically: p1 (left), p2 (right)
        let p2 = session.split_pane(0, SplitAxis::Vertical);
        assert_eq!(session.session.workspace.tabs()[0].active_pane_id(), p2);

        // Move Left -> p1
        session.session.focus_direction(-1, 0);
        assert_eq!(session.session.workspace.tabs()[0].active_pane_id(), p1);

        // Move Right -> p2
        session.session.focus_direction(1, 0);
        assert_eq!(session.session.workspace.tabs()[0].active_pane_id(), p2);

        // Split horizontally: p2 (top-right), p3 (bottom-right)
        let p3 = session.split_pane(0, SplitAxis::Horizontal);
        let session = &mut session.session;
        assert_eq!(session.workspace.tabs()[0].active_pane_id(), p3);

        // Move Up -> p2
        session.focus_direction(0, -1);
        assert_eq!(session.workspace.tabs()[0].active_pane_id(), p2);

        // Move Down -> p3
        session.focus_direction(0, 1);
        assert_eq!(session.workspace.tabs()[0].active_pane_id(), p3);

        // Move Left from p3 -> p1 (overlapping full vertical span on left)
        session.focus_direction(-1, 0);
        assert_eq!(session.workspace.tabs()[0].active_pane_id(), p1);

        // Test zoom interaction: Zoom p1, then navigate right -> should unzoom and switch to right pane
        session.toggle_zoom();
        assert_eq!(session.workspace.tabs()[0].zoomed_pane(), Some(p1));

        session.focus_direction(1, 0);
        assert_eq!(
            session.workspace.tabs()[0].zoomed_pane(), None,
            "Navigating panes must unzoom"
        );
        let active = session.workspace.tabs()[0].active_pane_id();
        assert!(
            active == p2 || active == p3,
            "Navigating right must focus one of the right panes"
        );
    }

    // -----------------------------------------------------------------------
    // Bracketed paste (DEC 2004)
    // -----------------------------------------------------------------------

    /// Drain a non-blocking pipe, simulating a child reading its stdin.
    fn drain(fd: &std::os::fd::OwnedFd, into: &mut Vec<u8>, cap: usize) {
        let mut buf = vec![0u8; 65536];
        loop {
            match rustix::io::read(fd, &mut buf) {
                Ok(0) | Err(rustix::io::Errno::AGAIN) => break,
                Ok(n) => into.extend_from_slice(&buf[..n]),
                Err(e) => panic!("read failed: {e}"),
            }
            if into.len() >= cap {
                break;
            }
        }
    }

    #[rstest]
    #[case::framed_multiline(
        true,
        b"\x1b[200~hello\r\nworld\x1b[201~",
        b"\x1b[200~hello\r\nworld\x1b[201~"
    )]
    #[case::empty_framed(true, b"\x1b[200~\x1b[201~", b"\x1b[200~\x1b[201~")]
    #[case::plain_delivery(false, b"\x1b[200~abc\x1b[201~", b"abc")]
    #[case::prefix_byte_as_data(false, b"\x1b[200~a\x02b\x1b[201~", b"a\x02b")]
    fn test_paste_delivery_mode(
        mut session: TestSession,
        #[case] bracketed_paste: bool,
        #[case] input: &[u8],
        #[case] expected: &[u8],
    ) {
        let (pane_id, pty_r) = session.add_pane_nb_write(0, Viewport::new(0, 0, 120, 40));
        let session = &mut session.session;
        if bracketed_paste {
            session
                .workspace
                .active_tab_mut()
                .pane_mut(pane_id)
                .unwrap()
                .grid
                .modes_mut()
                .set_bracketed_paste(true);
        }

        let key_path = session.ingest_stdin(input);
        assert_eq!(key_path, Some(Vec::<u8>::new()));
        assert!(!session.paste.in_paste());

        let mut received = Vec::new();
        drain(&pty_r, &mut received, usize::MAX);
        assert_eq!(received, expected);
    }

    #[rstest]
    fn test_paste_split_start_marker_across_reads(mut session: TestSession) {
        let (pane_id, pty_r) = session.add_pane_nb_write(0, Viewport::new(0, 0, 120, 40));
        let session = &mut session.session;
        session
            .workspace
            .active_tab_mut()
            .pane_mut(pane_id)
            .unwrap()
            .grid
            .modes_mut()
            .set_bracketed_paste(true);

        let r1 = session.ingest_stdin(b"abc\x1b[2");
        assert_eq!(
            r1,
            Some(b"abc".to_vec()),
            "bytes before the marker are keystrokes, not paste"
        );
        assert!(
            !session.paste.in_paste(),
            "incomplete start marker must not begin paste mode yet"
        );
        assert_eq!(
            session.paste.carry(),
            b"\x1b[2".to_vec(),
            "split marker bytes held in carry"
        );

        let r2 = session.ingest_stdin(b"00~def\x1b[201~");
        assert_eq!(r2, Some(Vec::<u8>::new()));

        let mut received = Vec::new();
        drain(&pty_r, &mut received, usize::MAX);
        assert_eq!(
            received, b"\x1b[200~def\x1b[201~",
            "carry completes the marker; paste content is only 'def'"
        );
    }

    #[rstest]
    fn test_paste_split_end_marker_watermark(mut session: TestSession) {
        let (_pane_id, pty_r) = session.add_pane_nb_write(0, Viewport::new(0, 0, 120, 40));
        let session = &mut session.session;

        assert_eq!(
            session.ingest_stdin(b"\x1b[200~hello wor"),
            Some(Vec::<u8>::new())
        );
        assert_eq!(session.ingest_stdin(b"ld\x1b[20"), Some(Vec::<u8>::new()));
        assert_eq!(session.ingest_stdin(b"1~"), Some(Vec::<u8>::new()));
        assert!(!session.paste.in_paste());

        let mut received = Vec::new();
        drain(&pty_r, &mut received, usize::MAX);
        assert_eq!(
            received, b"hello world",
            "no byte may be lost at read boundaries"
        );
    }

    #[rstest]
    #[case::lone_esc(b"\x1b")]
    #[case::end_without_start(b"hi\x1b[201~")]
    fn test_paste_passthrough_key_bytes(mut session: TestSession, #[case] input: &[u8]) {
        let (_pane_id, _pty_r) = session.add_pane_nb_write(0, Viewport::new(0, 0, 120, 40));
        let session = &mut session.session;

        let r = session.ingest_stdin(input);
        assert_eq!(r, Some(input.to_vec()));
        assert!(!session.paste.in_paste());
        assert_eq!(session.paste.carry(), []);
    }

    #[rstest]
    fn test_large_paste_pending_queue_no_truncation(mut session: TestSession) {
        let (_pane_id, pty_r) = session.add_pane_nb_write(0, Viewport::new(0, 0, 120, 40));
        let session = &mut session.session;

        let big = vec![b'x'; 200_000];
        session.deliver_paste(&big);

        let mut received = Vec::new();
        while received.len() < big.len() {
            drain(&pty_r, &mut received, big.len());
            if received.len() >= big.len() {
                break;
            }
            // Simulate the flush timer tick (25 ms in production).
            session.flush_pty_writes();
        }
        assert_eq!(
            received.len(),
            big.len(),
            "large paste must not be truncated by EAGAIN"
        );
        assert!(!session.workspace.active_tab()
            .panes()
            .values()
            .next()
            .unwrap()
            .pty
            .has_pending());
    }

    #[rstest]
    fn test_stash_pane_and_restore_as_split(mut session: TestSession) {
        session.add_pane(101, Viewport::new(0, 1, 120, 39));
        session.split_pane(102, SplitAxis::Vertical);
        let session = &mut session.session;

        assert_eq!(session.workspace.tabs()[0].pane_count(), 2);
        let active_id = session.workspace.tabs()[0].active_pane_id();

        // 1. Stash the active pane
        let stashed_id = session
            .stash_pane()
            .expect("stashing active pane should succeed");
        assert_eq!(stashed_id, active_id);
        assert_eq!(session.workspace.tabs()[0].pane_count(), 1);
        assert!(session.workspace.stashed().contains_key(&stashed_id));

        // 2. The remaining pane should now occupy the full layout
        let remaining_id = session.workspace.tabs()[0].active_pane_id();
        assert_ne!(remaining_id, stashed_id);
        let remaining_pane = &session.workspace.tabs()[0].panes()[&remaining_id];
        assert_eq!(remaining_pane.viewport().bound().width, 120);

        // 3. Restore the stashed pane
        let restored_id = session
            .restore_pane(stashed_id)
            .expect("restore should succeed");
        assert_eq!(restored_id, stashed_id);
        assert_eq!(session.workspace.tabs()[0].pane_count(), 2);
        assert!(!session.workspace.stashed().contains_key(&stashed_id));
    }

    #[rstest]
    fn test_stash_only_pane_guard_rejected(mut session: TestSession) {
        session.add_pane(101, Viewport::new(0, 1, 120, 39));
        let session = &mut session.session;

        // Stashing the only pane in the only tab must be rejected
        assert_eq!(session.workspace.tabs()[0].pane_count(), 1);
        let res = session.stash_pane();
        assert!(res.is_err());
        assert_eq!(session.workspace.tabs()[0].pane_count(), 1);
        assert!(session.workspace.stashed().is_empty());
    }

    #[rstest]
    fn test_stashed_pane_shows_in_pane_switcher_and_restores(mut session: TestSession) {
        session.add_pane(101, Viewport::new(0, 1, 60, 39));
        session.split_pane(102, SplitAxis::Vertical);
        let session = &mut session.session;

        let stashed_id = session.stash_pane().unwrap();

        // Open pane_switcher
        session.open_switcher();
        assert!(session.interaction.is_switcher());

        let tree = session.interaction.switcher().unwrap();
        let stashed_target = tree.entries().iter().find_map(|e| match e.target() {
            PaneSwitcherTarget::StashedPane { pane_id } => Some(pane_id),
            _ => None,
        });
        assert_eq!(stashed_target, Some(stashed_id));

        // Apply target restores the pane
        session.select_switcher_target(PaneSwitcherTarget::StashedPane {
            pane_id: stashed_id,
        });
        assert!(!session.interaction.is_switcher());
        assert_eq!(session.workspace.tabs()[0].pane_count(), 2);
        assert!(session.workspace.stashed().is_empty());
    }

    #[rstest]
    #[case::tokyo_night("set-theme tokyo-night", true, Some("tokyo-night"))]
    #[case::light("set-theme light", true, Some("light"))]
    #[case::catppuccin("set-theme catppuccin", true, Some("catppuccin-mocha"))]
    #[case::gruvbox("set-theme gruvbox", true, Some("gruvbox-dark"))]
    #[case::nord("set-theme nord", true, Some("nord"))]
    #[case::ansi("set-theme ansi", true, Some("ansi-default"))]
    #[case::nonexistent("set-theme nonexistent", false, None)]
    fn test_theme_control_command(
        mut session: TestSession,
        #[case] cmd: &str,
        #[case] expect_ok: bool,
        #[case] expected_name: Option<&str>,
    ) {
        let resp = session.session.dispatch_command(cmd);
        let expected_status = if expect_ok {
            "\"status\":\"ok\""
        } else {
            "\"status\":\"error\""
        };
        assert!(resp.contains(expected_status), "got {resp}");
        if let Some(name) = expected_name {
            assert_eq!(session.session.theme.name, name);
        }
    }

    #[rstest]
    fn test_rename_tab_control_command(mut session: TestSession) {
        let resp_rename = session.session.dispatch_command("rename-tab my-custom-tab");
        assert!(resp_rename.contains("\"status\":\"ok\""));
        assert_eq!(session.session.workspace.active_tab().title, "my-custom-tab");
    }

    #[rstest]
    fn test_stashed_pane_preserves_origin_horizontal_split(
        #[with(280, 40)] mut session: TestSession,
    ) {
        session.add_pane(101, Viewport::new(0, 1, 280, 39));
        session.split_pane(102, SplitAxis::Horizontal);
        let session = &mut session.session;

        let bottom_id = session.workspace.tabs()[0].active_pane_id();
        assert_eq!(session.workspace.tabs()[0].panes()[&bottom_id].viewport().bound().width, 280);

        let stashed_id = session.stash_pane().unwrap();
        assert_eq!(stashed_id, bottom_id);
        assert_eq!(
            session.workspace.stashed()[&stashed_id].origin_axis,
            Some(SplitAxis::Horizontal)
        );

        let restored_id = session.restore_pane(stashed_id).unwrap();
        assert_eq!(restored_id, stashed_id);

        // Crucial invariant: Restored pane must restore as Horizontal split (width 280), NOT vertical!
        assert_eq!(session.workspace.tabs()[0].panes()[&restored_id].viewport().bound().width, 280);
        assert_eq!(session.workspace.tabs()[0].pane_count(), 2);
    }

    #[rstest]
    fn test_toggle_split_and_swap_control_command(mut session: TestSession) {
        session.add_pane(101, Viewport::new(0, 1, 120, 39));
        session.split_pane(102, SplitAxis::Horizontal);
        let session = &mut session.session;

        let resp = session.dispatch_command("flip-split");
        assert!(resp.contains("\"status\":\"ok\""));
        assert!(resp.contains("\"new_axis\":\"Vertical\""));

        let resp2 = session.dispatch_command("flip-split");
        assert!(resp2.contains("\"status\":\"ok\""));
        assert!(resp2.contains("\"new_axis\":\"Horizontal\""));

        let resp3 = session.dispatch_command("swap-pane");
        assert!(resp3.contains("\"status\":\"ok\""));
    }

    #[rstest]
    fn test_handle_child_exit_closes_pane_and_cleans_mapping(mut session: TestSession) {
        session.add_pane(101, Viewport::new(0, 1, 120, 39));
        session.split_pane(102, SplitAxis::Vertical);
        let session = &mut session.session;

        assert_eq!(session.workspace.tabs()[0].pane_count(), 2);
        let pane2_id = session.workspace.tabs()[0].active_pane_id();

        // Simulate child process exit via handle_child_exit
        session.handle_child_exit(pane2_id);

        // Pane 2 should be cleanly closed and removed from both panes and pid_to_pane
        assert_eq!(session.workspace.tabs()[0].pane_count(), 1);
        assert!(!session.workspace.pid_to_pane().contains_key(&102));
        assert_eq!(
            session.workspace.tabs()[0]
                .panes()
                .values()
                .next()
                .unwrap()
                .viewport()
                .bound()
                .width,
            120
        );
    }

    #[rstest]
    fn test_focus_reporting_emits_focus_in_and_out(mut session: TestSession) {
        let (p1, r1) = session.add_pane_nb_write(101, Viewport::new(0, 1, 60, 39));
        let (p2, r2) = session.split_pane_nb_write(102, SplitAxis::Vertical);
        let session = &mut session.session;

        // Enable Mode 1004 (Focus Reporting) on both panes
        for pid in [p1, p2] {
            session
                .workspace
                .tab_mut(0)
                .unwrap()
                .pane_mut(pid)
                .unwrap()
                .grid
                .modes_mut()
                .set_focus_reporting(true);
        }

        // Drain any initial bytes from pipes
        let mut buf = [0u8; 64];
        let _ = rustix::io::read(&r1, &mut buf);
        let _ = rustix::io::read(&r2, &mut buf);

        // Switch focus from p2 back to p1
        session.update_pane_focus(p2, p1);

        // p2 must have received FocusOut (\x1b[O)
        let n = rustix::io::read(&r2, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x1b[O");

        // p1 must have received FocusIn (\x1b[I)
        let n = rustix::io::read(&r1, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x1b[I");
    }

    #[rstest]
    fn test_active_pane_cwd_resolution(mut session: TestSession) {
        let p1 = session.add_pane(101, Viewport::new(0, 1, 120, 39));
        let session = &mut session.session;

        // Initially no cwd
        assert_eq!(session.active_pane_cwd(), None);

        // Simulate shell emitting OSC 7 for /tmp
        *session.workspace.tab_mut(0).unwrap()
            .pane_mut(p1)
            .unwrap()
            .grid
            .host_mut()
            .cwd_mut() = Some(std::path::PathBuf::from("/tmp"));
        assert_eq!(
            session.active_pane_cwd(),
            Some(std::path::PathBuf::from("/tmp"))
        );
    }

    #[rstest]
    fn test_session_metadata_in_ipc_and_osc2_title(mut session: TestSession) {
        let _p1 = session.add_pane(101, Viewport::new(0, 1, 120, 39));

        assert_eq!(session.session.host.pid, std::process::id());
        assert!(session.session.host.terminal_pid > 0);

        let expected_pid = format!(r#""pid":{}"#, session.session.host.pid);
        let expected_term_pid = format!(r#""terminal_pid":{}"#, session.session.host.terminal_pid);

        for cmd in ["list-tree", "list-panes", "get-session"] {
            let res = session.session.dispatch_command(cmd);
            assert!(res.contains(&expected_pid));
            assert!(res.contains(&expected_term_pid));
            assert!(res.contains(r#""tty":"#));
            assert!(res.contains(r#""session":{"#));
        }

        session.session.update_window_title();
        let mut buf = [0u8; 256];
        let n = rustix::io::read(&session.stdout_r, &mut buf).unwrap();
        let emitted = String::from_utf8_lossy(&buf[..n]);
        assert!(
            emitted.contains("\x1b]2;smux"),
            "Expected OSC 2 title sequence, got {emitted:?}"
        );
    }

    #[rstest]
    fn test_drain_pty_fair_quantum_yields_and_resumes(#[with(80, 24)] mut session: TestSession) {
        let (p1, w1) = session.add_nb_pane_with_write(101);

        let payload = vec![b'A'; 12 * 1024];
        rustix::io::write(&w1, &payload).unwrap();

        let mut read_buf = vec![0u8; 4096];
        let pane = session.session.workspace.tab_mut(0).unwrap().pane_mut(p1).unwrap();
        assert_eq!(
            pane.drain(&mut read_buf, 2),
            Drain::Active {
                bytes: 8192,
                yielded: true,
            }
        );
        assert_eq!(
            pane.drain(&mut read_buf, 2),
            Drain::Active {
                bytes: 4096,
                yielded: false,
            }
        );
    }

    #[rstest]
    fn test_tab_bar_dirty_latch_skips_redundant_redraw(#[with(80, 24)] mut session: TestSession) {
        let _p1 = session.add_pane(101, Viewport::new(0, 0, 80, 23));
        let session = &mut session.session;

        assert!(session.tab_bar.is_dirty());
        session.render_frame().unwrap();
        assert!(!session.tab_bar.is_dirty());

        // Pane-only render should keep tab_bar_dirty == false
        session.needs_render = true;
        session.render_frame().unwrap();
        assert!(!session.tab_bar.is_dirty());

        // Renaming tab marks tab_bar_dirty == true again
        let _ = session.dispatch_command("rename-tab dev");
        assert!(session.tab_bar.is_dirty());
        session.render_frame().unwrap();
        assert!(!session.tab_bar.is_dirty());
    }

    #[rstest]
    fn test_horizontal_split_preserves_top_pane_scrollback(
        #[with(80, 25)] mut session: TestSession,
    ) {
        let p1 = session.add_pane(0, Viewport::new(0, 0, 80, 24));

        // Populate 20 lines in pane 1 (rows 0..20)
        {
            use std::fmt::Write as _;
            let pane1 = session.session.workspace.tab_mut(0).unwrap().pane_mut(p1).unwrap();
            let mut text = String::new();
            for i in 0..20 {
                let _ = write!(text, "line-{i:02}");
                if i < 19 {
                    text.push_str("\r\n");
                }
            }
            pane1.feed_vte(text.as_bytes());
            assert_eq!(pane1.buffer().head(), 0);
            assert_eq!(pane1.grid.cursor_row(), 19);
        }

        // Split horizontally: top pane shrinks from 24 rows down to ~12 rows
        let _p2 = session.split_pane(0, SplitAxis::Horizontal);

        let pane1 = session.session.workspace.tabs()[0].pane(p1).unwrap();
        let new_h = pane1.grid.height();
        assert!(
            new_h < 20,
            "top pane should have shrunk below 20 rows, got {new_h}"
        );

        // Overflow top lines must have been pushed into scrollback (none lost)
        let expected_scrolled = 20 - new_h;
        assert_eq!(pane1.buffer().head(), expected_scrolled);
        assert_eq!(pane1.grid.cursor_row(), new_h - 1);

        // Verify line-00 is preserved at the start of scrollback and line-19 is at the bottom of the live grid
        let first_sb: String = pane1
            .buffer()
            .line(0)
            .iter()
            .take(7)
            .filter_map(|c| char::from_u32(c.codepoint))
            .collect();
        assert_eq!(first_sb, "line-00");
        let last_live: String = pane1
            .grid
            .row_cells(new_h - 1)
            .iter()
            .take(7)
            .filter_map(|c| char::from_u32(c.codepoint))
            .collect();
        assert_eq!(last_live, "line-19");
    }

    #[rstest]
    fn test_split_and_close_while_zoomed_unzooms_cleanly(mut session: TestSession) {
        let p1 = session.add_pane(0, Viewport::new(0, 0, 120, 39));
        let _p2 = session.split_pane(0, SplitAxis::Vertical);

        // Focus p1 and zoom it.
        session.session.workspace.active_tab_mut().focus_pane(p1);
        session.session.toggle_zoom();
        assert_eq!(session.session.workspace.active_tab().zoomed_pane(), Some(p1));
        assert_eq!(
            session.session.workspace.active_tab().pane(p1).unwrap().bound().width,
            120
        );

        // Splitting while zoomed must unzoom first and render the new active pane.
        let p3 = session.split_pane(0, SplitAxis::Horizontal);
        assert_eq!(session.session.workspace.active_tab().zoomed_pane(), None);
        assert_eq!(session.session.workspace.active_tab().active_pane_id(), p3);
        let p1_rect = session.session.workspace.active_tab().pane(p1).unwrap().bound();
        let p3_rect = session.session.workspace.active_tab().pane(p3).unwrap().bound();
        assert_eq!(p1_rect.width, 60);
        assert_eq!(p3_rect.width, 60);

        session
            .session
            .workspace
            .active_tab_mut()
            .pane_mut(p3)
            .unwrap()
            .feed_vte(b"typed");
        session.session.needs_render = true;
        session.session.render_frame().unwrap();
        let row = session.session.compositor.front_row(p3_rect.y as usize);
        let text: String = row[p3_rect.x as usize..p3_rect.x as usize + 5]
            .iter()
            .filter_map(|c| char::from_u32(c.codepoint))
            .collect();
        assert_eq!(text, "typed");

        // Closing the zoomed pane must also clear zoom so remaining panes render.
        session.session.toggle_zoom();
        assert_eq!(session.session.workspace.active_tab().zoomed_pane(), Some(p3));
        session.session.remove_pane(p3);
        assert_eq!(session.session.workspace.active_tab().zoomed_pane(), None);
    }

    #[rstest]
    fn test_focus_direction_unzoom_restores_pane_geometry(mut session: TestSession) {
        let p1 = session.add_pane(0, Viewport::new(0, 0, 120, 39));
        let p2 = session.split_pane(0, SplitAxis::Vertical);

        session.session.workspace.active_tab_mut().focus_pane(p1);
        session.session.toggle_zoom();
        assert_eq!(
            session.session.workspace.active_tab().pane(p1).unwrap().bound().width,
            120
        );

        session.session.focus_direction(1, 0);
        assert_eq!(session.session.workspace.active_tab().zoomed_pane(), None);
        assert_eq!(session.session.workspace.active_tab().active_pane_id(), p2);
        assert_eq!(
            session.session.workspace.active_tab().pane(p1).unwrap().bound().width,
            60
        );
        assert_eq!(
            session.session.workspace.active_tab().pane(p2).unwrap().bound().width,
            59
        );
    }

    #[rstest]
    fn test_resize_syncs_pane_cursor_and_renders_new_typing(mut session: TestSession) {
        let p1 = session.add_pane(0, Viewport::new(0, 0, 120, 39));
        {
            let pane = session.session.workspace.active_tab_mut().pane_mut(p1).unwrap();
            pane.feed_vte(b"\x1b[35;50Hhi");
            assert_eq!(pane.grid.cursor_pos().row, 34);
        }

        // Shrink host terminal from 120x40 to 80x20.
        session.session.handle_resize(80, 20);
        {
            let pane = session.session.workspace.active_tab().pane(p1).unwrap();
            assert_eq!(pane.viewport().cursor(), pane.grid.cursor_pos());
            assert!(pane.grid.cursor_pos().row < 19);
        }

        // Typing after resize must appear in the pane and compositor buffer.
        {
            let pane = session.session.workspace.active_tab_mut().pane_mut(p1).unwrap();
            pane.feed_vte(b"\r\nnext");
        }
        session.session.render_frame().unwrap();
        let pane = session.session.workspace.active_tab().pane(p1).unwrap();
        let r = pane.bound().y as usize + pane.grid.cursor_pos().row;
        let row = session.session.compositor.front_row(r);
        let text: String = row[..4]
            .iter()
            .filter_map(|c| char::from_u32(c.codepoint))
            .collect();
        assert_eq!(text, "next");
    }

    #[rstest]
    fn test_resize_skips_unchanged_pane_and_pre_render_clear(mut session: TestSession) {
        let p1 = session.add_pane(0, Viewport::new(0, 0, 120, 39));
        let p2 = session.split_pane(0, SplitAxis::Vertical);
        let _p3 = session.split_pane(0, SplitAxis::Horizontal);
        session.session.render_frame().unwrap();

        // Drain stdout_r from initial render.
        let mut buf = [0u8; 4096];
        while rustix::io::read(&session.stdout_r, &mut buf).is_ok() {}

        // Resizing the p2/p3 split must leave untouched neighbor p1 undamaged.
        session.session.workspace.active_tab_mut().resize_pane(ResizeDirection::Down, 4);
        assert!(
            session.session.workspace.active_tab().pane(p1).unwrap().viewport().damage().is_empty(),
            "unchanged neighbor p1 must not be re-damaged"
        );
        assert!(
            !session.session.workspace.active_tab().pane(p2).unwrap().viewport().damage().is_empty(),
            "resized pane p2 must be damaged"
        );

        // Host handle_resize must not emit \x1b[2J before render_frame().
        session.session.handle_resize(100, 30);
        let pre_render = rustix::io::read(&session.stdout_r, &mut buf);
        assert!(
            pre_render.is_err(),
            "handle_resize must not flush pre-render clear_screen"
        );
    }

    // ---- Layout ownership regressions (docs/65 Rule 6) -------------------

    fn bar_text(session: &Session) -> String {
        let row = session.tab_bar_rect().y as usize;
        session
            .compositor
            .front_row(row)
            .iter()
            .filter_map(|c| char::from_u32(c.codepoint))
            .collect()
    }

    fn assert_host_in_sync(session: &Session) {
        for row in 0..session.screen_rows as usize {
            assert_eq!(
                session.compositor.front_row(row),
                session.compositor.back_row(row),
                "row {row} was never emitted to the host: front/back diverged"
            );
        }
    }

    /// A pane rect that reaches into the chrome row (what a stale layout
    /// looks like) must be clipped, never painted over the bar.
    #[rstest]
    fn oversized_pane_cannot_paint_the_tab_bar_row(#[with(80, 24)] mut session: TestSession) {
        let p1 = session.add_pane(0, Viewport::new(0, 0, 80, 23));
        let session = &mut session.session;

        session.render_frame().unwrap();
        let bar_row = session.tab_bar_rect().y as usize;
        let clean: Vec<TerminalCell> = session.compositor.front_row(bar_row).to_vec();

        let pane = session.workspace.tab_mut(0).unwrap().pane_mut(p1).unwrap();
        pane.resize(Rect::new(0, 0, 80, 24));
        pane.mark_damaged();
        session.tab_bar.mark_dirty();
        session.needs_render = true;
        session.render_frame().unwrap();

        assert_eq!(
            session.compositor.front_row(bar_row),
            clean.as_slice(),
            "pane content must never reach the chrome row"
        );
    }

    /// Closing tabs must blank the columns the closed labels occupied — the
    /// reported "stray 2 after closing tabs" artifact, reproduced at the
    /// compositor level where the stale glyph used to hide.
    #[rstest]
    fn closing_tabs_never_leaves_stale_labels_in_the_bar(#[with(80, 24)] mut session: TestSession) {
        let session = &mut session.session;
        for _ in 1..5 {
            session.new_tab(None).unwrap();
        }
        session.render_frame().unwrap();

        for _ in 0..3 {
            session.close_tab(1);
            session.render_frame().unwrap();
            assert_host_in_sync(session);
        }

        let text = bar_text(session);
        assert!(text.contains("#1") && text.contains("#5"), "got {text:?}");
        for stale in ["#2", "#3", "#4"] {
            assert!(!text.contains(stale), "stale label {stale:?} in {text:?}");
        }
    }

    /// Tab identity is monotonic: closing tab 2 must not let the next tab
    /// reuse id 2 while another tab still answers to it.
    #[rstest]
    fn tab_ids_stay_unique_after_close_and_create(#[with(80, 24)] mut session: TestSession) {
        let session = &mut session.session;
        for _ in 1..5 {
            session.new_tab(None).unwrap();
        }
        assert_eq!(session.new_tab(None).unwrap(), 6);
        session.close_tab(2);
        let fresh = session.new_tab(None).unwrap();
        assert_eq!(fresh, 7, "ids are allocated once, never recycled");
        assert_eq!(session.workspace.tabs().iter().filter(|t| t.id == fresh).count(), 1);
        let mut ids: Vec<u32> = session.workspace.tabs().iter().map(|t| t.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), session.workspace.tab_count(), "duplicate tab ids: {ids:?}");
    }

    #[rstest::rstest]
    #[case::disabled(b"\x1b[A\x1b[B\x1b[C\x1b[D", false, b"\x1b[A\x1b[B\x1b[C\x1b[D")]
    #[case::up(b"\x1b[A", true, b"\x1bOA")]
    #[case::down(b"\x1b[B", true, b"\x1bOB")]
    #[case::right(b"\x1b[C", true, b"\x1bOC")]
    #[case::left(b"\x1b[D", true, b"\x1bOD")]
    #[case::home(b"\x1b[H", true, b"\x1bOH")]
    #[case::end(b"\x1b[F", true, b"\x1bOF")]
    #[case::plain_text(b"hello world\n", true, b"hello world\n")]
    fn test_rewrite_decckm_keys(
        #[case] input: &[u8],
        #[case] cursor_key_mode: bool,
        #[case] expected: &[u8],
    ) {
        use crate::mux::input::rewrite_decckm_keys;
        assert_eq!(rewrite_decckm_keys(input, cursor_key_mode).as_ref(), expected);
    }
}

#[cfg(test)]
mod attention_tests {
    use super::*;

    #[fixture]
    fn session_80x24() -> TestSession {
        TestSession::new(80, 24)
    }

    fn feed(pane_id: u32, session: &mut Session, bytes: &[u8]) {
        let tab = session.workspace.tab_mut(0).unwrap();
        let pane = tab.pane_mut(pane_id).unwrap();
        pane.feed_vte(bytes);
    }

    fn render_and_drain(session: &mut Session, stdout_r: &OwnedFd) -> Vec<u8> {
        session.needs_render = true;
        session.render_frame().unwrap();
        let mut out = Vec::new();
        let mut buf = vec![0u8; 65536];
        loop {
            match rustix::io::read(stdout_r, &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
            }
        }
        out
    }

    #[rstest]
    fn attention_drain_attributes_background_and_routes_bells_by_focus(
        mut session_80x24: TestSession,
    ) {
        let p1 = session_80x24.add_nb_pane(201);
        let p2 = session_80x24.add_nb_pane(202);
        let session = &mut session_80x24.session;
        let stdout_r = &session_80x24.stdout_r;
        assert_eq!(session.workspace.tabs()[0].active_pane_id(), p2, "p1 is background");
        let tab_no = session.workspace.tabs()[0].id;

        // 1. Background notification: emitted THIS frame, pane-attributed.
        feed(p1, session, b"\x1b]9;opencode needs input\x07");
        let out = render_and_drain(session, stdout_r);
        let expected_prefix = format!("]777;notify;tab {tab_no} ");
        assert!(
            String::from_utf8_lossy(&out).contains(&expected_prefix),
            "background OSC 9 must be re-emitted with pane attribution, got {:?}",
            String::from_utf8_lossy(&out)
        );
        assert!(String::from_utf8_lossy(&out).contains("opencode needs input"));
        assert!(
            session.workspace.tabs()[0].panes()[&p1]
                .grid
                .host()
                .pending_events()
                .is_empty(),
            "hidden-pane queues must drain (no stale burst on focus)"
        );

        // 2. Background bell: latched only, never forwarded to the host.
        feed(p1, session, b"\x07");
        let out = render_and_drain(session, stdout_r);
        assert!(
            session.workspace.tabs()[0].panes()[&p1].grid.host().bell_latched(),
            "background bell must survive as badge source"
        );
        assert!(
            !out.contains(&0x07),
            "background bell must not reach the host BEL"
        );

        // IPC exposes the same derivation as the tab badge (docs/62 §2.4).
        let tabs_json = session.dispatch_command("list-tabs");
        assert!(
            tabs_json.contains(r#""attention":"bell""#),
            "latched background bell must surface via IPC, got {tabs_json}"
        );

        // 3. Focus arrives: latch consumed silently, no BEL replay.
        session.workspace.tab_mut(0).unwrap().focus_pane_if_present(p1);
        let out = render_and_drain(session, stdout_r);
        assert!(
            !session.workspace.tabs()[0].panes()[&p1].grid.host().bell_latched(),
            "visiting the pane acknowledges its bell"
        );
        assert!(!out.contains(&0x07), "no retrospective BEL replay");

        // 4. Bell while watched: forwarded raw (foot policy applies).
        feed(p1, session, b"\x07");
        let out = render_and_drain(session, stdout_r);
        assert!(
            out.contains(&0x07),
            "active-pane bell must forward raw BEL to the host"
        );
        assert!(!session.workspace.tabs()[0].panes()[&p1].grid.host().bell_latched());

        // 5. 7501 Blocked in a hidden pane -> tab badge "⚠" painted.
        session.workspace.tab_mut(0).unwrap().focus_pane_if_present(p2);
        feed(
            p1,
            session,
            b"\x1b]7501;state=blocked:kind=question\x07",
        );
        let out = render_and_drain(session, stdout_r);
        assert!(
            String::from_utf8_lossy(&out).contains('⚠'),
            "7501 blocked pane must badge its tab, got {:?}",
            String::from_utf8_lossy(&out)
        );

        // 6. Visiting the pane removes the badge (watched pane never badges).
        session.workspace.tab_mut(0).unwrap().focus_pane_if_present(p1);
        let out = render_and_drain(session, stdout_r);
        assert!(
            !String::from_utf8_lossy(&out).contains('⚠'),
            "badge must vanish once the pane is watched"
        );
    }

    #[rstest]
    fn background_tab_and_stashed_reads_wake_attention_drain(mut session_80x24: TestSession) {
        // Regression (docs/62 §7): the drain lives in render_frame; reads that
        // only touch non-visible panes must still schedule it.
        let (p1, w1) = session_80x24.add_nb_pane_with_write(301);

        // Second tab WITHOUT new_tab (it spawns a real shell).
        session_80x24.session.workspace.push_tab(Tab::new(2, "#2".to_string()));
        session_80x24.session.switch_tab(1);
        let (p2, w2) = session_80x24.add_nb_pane_with_write(302);
        let session = &mut session_80x24.session;
        let stdout_r = &session_80x24.stdout_r;
        session.switch_tab(0);

        // A. Notification from a pane in a BACKGROUND TAB.
        rustix::io::write(&w2, b"\x1b]9;opencode (tab 2) needs input\x07").unwrap();
        session.needs_render = false;
        session.handle_pty_read(p2);
        assert!(
            session.needs_render,
            "background-tab pty read must wake the attention drain"
        );
        let out = render_and_drain(session, stdout_r);
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("]777;notify;tab 2") && text.contains("needs input"),
            "background-tab notification must be emitted while AWAY, got {text:?}"
        );

        // B. Notification from a STASHED pane (docs/54 pool).
        session.stash_pane().unwrap(); // parks p1 (tab 0)
        rustix::io::write(&w1, b"\x1b]9;stashed build finished\x07").unwrap();
        session.needs_render = false;
        session.handle_pty_read(p1);
        assert!(
            session.needs_render,
            "stashed-pane pty read must wake the attention drain"
        );
        let out = render_and_drain(session, stdout_r);
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("stashed #") && text.contains("stashed build finished"),
            "stashed-pane notification must surface with attribution, got {text:?}"
        );
    }

    #[rstest]
    fn sixel_art_is_erased_by_later_unchanged_cells(mut session_80x24: TestSession) {
        // docs/63 reproduction: rmpc "clears" album art by writing spaces over
        // cells the grid already believes are blank; the overlay force must
        // still re-emit them so the host deletes the pixels.
        let p1 = session_80x24.add_nb_pane(401);
        let session = &mut session_80x24.session;
        let stdout_r = &session_80x24.stdout_r;

        feed(
            p1,
            session,
            b"\x1b[4;11H\x1bP0;1;q\"1;1;40;32#0~\x1b\\",
        );
        let out1 = render_and_drain(session, stdout_r);
        let f1 = String::from_utf8_lossy(&out1);
        assert!(
            f1.contains("\x1bP0;1q\"1;1;40;32"),
            "image must be forwarded to the host"
        );
        assert!(
            session.workspace.tabs()[0].panes()[&p1]
                .grid
                .host()
                .sixel_overlay()
                .is_some(),
            "armed overlay must be retained after the image frame"
        );

        // Same-looking blank writes over the art area must force re-emission
        // (ECH runs of 10 cells starting at the image columns).
        feed(
            p1,
            session,
            b"\x1b[4;11H          \x1b[5;11H          ",
        );
        let out2 = render_and_drain(session, stdout_r);
        let f2 = String::from_utf8_lossy(&out2);
        assert!(
            f2.contains("\x1b[10X") && f2.contains("\x1b[6;11H"),
            "unchanged blanks over live graphics must still reach the host, got {f2:?}"
        );
    }

    #[rstest]
    #[case::osc9_progress(b"\x1b]9;4;2;50\x07", "\x1b]9;4;2;50\x07", "]9;4", "\x1b]9;4;0\x07")]
    #[case::pointer_shape(b"\x1b]22;crosshair\x1b\\", "\x1b]22;crosshair\x1b\\", "]22;", "\x1b]22;default\x1b\\")]
    fn host_mirror_is_change_only_and_clears_on_focus(
        mut session_80x24: TestSession,
        #[case] seq: &[u8],
        #[case] expected_emit: &str,
        #[case] prefix: &str,
        #[case] expected_clear: &str,
    ) {
        let p1 = session_80x24.add_nb_pane(401);
        let session = &mut session_80x24.session;
        let stdout_r = &session_80x24.stdout_r;

        feed(p1, session, seq);
        let f1 = String::from_utf8_lossy(&render_and_drain(session, stdout_r)).into_owned();
        assert!(f1.contains(expected_emit), "must emit once, got {f1:?}");

        let f2 = String::from_utf8_lossy(&render_and_drain(session, stdout_r)).into_owned();
        assert!(!f2.contains(prefix), "unchanged must not re-emit, got {f2:?}");

        let _p2 = session_80x24.add_nb_pane(402); // activates the new pane
        let session = &mut session_80x24.session;
        let stdout_r = &session_80x24.stdout_r;
        let f3 = String::from_utf8_lossy(&render_and_drain(session, stdout_r)).into_owned();
        assert!(
            f3.contains(expected_clear),
            "focus switch to fresh pane must reset mirror, got {f3:?}"
        );

        let f4 = String::from_utf8_lossy(&render_and_drain(session, stdout_r)).into_owned();
        assert!(
            !f4.contains(prefix),
            "clear is edge-triggered, not level-triggered, got {f4:?}"
        );
    }

    #[rstest]
    fn sixel_art_survives_writes_outside_overlay_columns(mut session_80x24: TestSession) {
        let p1 = session_80x24.add_nb_pane(402);
        let session = &mut session_80x24.session;
        let stdout_r = &session_80x24.stdout_r;

        // Draw Sixel at col 10..15, row 3..5 (1-based row 4..5).
        feed(
            p1,
            session,
            b"\x1b[4;11H\x1bP0;1;q\"1;1;40;32#0~\x1b\\",
        );
        let _ = render_and_drain(session, stdout_r);

        // Update queue text on the SAME rows at col 30 (outside Sixel overlay).
        feed(p1, session, b"\x1b[4;31Hrow1\x1b[5;31Hrow2");
        let out2 = render_and_drain(session, stdout_r);
        let f2 = String::from_utf8_lossy(&out2);
        assert!(
            !f2.contains("\x1b[4;11H") && !f2.contains("\x1b[5;11H") && !f2.contains("\x1b[5X"),
            "writes outside sixel columns must not erase sixel overlay, got {f2:?}"
        );
    }

    #[rstest]
    fn sixel_in_inactive_split_pane_is_forwarded(mut session_80x24: TestSession) {
        let p1 = session_80x24.add_nb_pane(403);
        let _p2 = session_80x24.split_nb_pane(404, crate::layout::bsp::SplitAxis::Horizontal);
        let session = &mut session_80x24.session;
        let stdout_r = &session_80x24.stdout_r;
        // Focus is now on p2 (bottom pane); p1 (top pane) emits Sixel after resize.
        feed(p1, session, b"\x1b[2;3H\x1bP0;1;q\"1;1;16;16#0~\x1b\\");
        let out = render_and_drain(session, stdout_r);
        let f = String::from_utf8_lossy(&out);
        assert!(
            f.contains("\x1bP0;1q\"1;1;16;16"),
            "inactive visible split pane must still forward sixel, got {f:?}"
        );
    }

    /// Feed a sixel image to `pane_id` and render so the compositor's
    /// live-pixel rect list includes it (`has_live_pixels` set).
    fn place_sixel(session: &mut Session, pane_id: u32, stdout_r: &OwnedFd) {
        feed(
            pane_id,
            session,
            b"\x1b[4;11H\x1bP0;1;q\"1;1;40;32#0~\x1b\\",
        );
        let _ = render_and_drain(session, stdout_r);
        assert!(
            session.workspace.tabs()[0].panes()[&pane_id]
                .grid
                .host()
                .sixel_overlay()
                .is_some(),
            "test precondition: overlay must be armed"
        );
        assert!(
            session.compositor.has_live_pixels(),
            "test precondition: host pixel mirror must be live"
        );
    }

    #[rstest]
    fn pixel_lifecycle_across_focus_detach_and_resize(mut session_80x24: TestSession) {
        let p1 = session_80x24.add_nb_pane(411);
        let p2 = session_80x24.split_nb_pane(412, SplitAxis::Vertical);
        let session = &mut session_80x24.session;
        let stdout_r = &session_80x24.stdout_r;
        place_sixel(session, p1, stdout_r);

        // A focus change keeps both panes visible and live pixels intact.
        session.update_pane_focus(p1, p2);
        let _ = render_and_drain(session, stdout_r);
        assert!(
            session.compositor.has_live_pixels(),
            "focus must not invalidate live pixels"
        );
        assert!(
            session.workspace.tabs()[0].panes()[&p1]
                .grid
                .host()
                .sixel_overlay()
                .is_some(),
            "focus must preserve pane-local overlay"
        );

        // Resize clears pane-local pixel overlays and reconciles compositor state.
        session.handle_resize(100, 30);
        let _ = render_and_drain(session, stdout_r);
        assert!(!session.compositor.has_live_pixels());
        assert!(
            session.workspace.tabs()[0].panes()[&p1]
                .grid
                .host()
                .sixel_overlay()
                .is_none()
        );

        // Re-arm and close pane: next render drops the detached pane's pixel rect.
        place_sixel(session, p1, stdout_r);
        session.remove_pane(p1);
        let _ = render_and_drain(session, stdout_r);
        assert!(
            !session.compositor.has_live_pixels(),
            "closing a pane must remove its pixel rects on the next frame"
        );
    }

    #[rstest]
    #[case::close(false)]
    #[case::stash(true)]
    fn pane_collapse_drops_survivor_stale_sixel_overlay(
        mut session_80x24: TestSession,
        #[case] stash: bool,
    ) {
        let p1 = session_80x24.add_nb_pane(412);
        let p2 = session_80x24.split_nb_pane(413, SplitAxis::Horizontal);
        place_sixel(&mut session_80x24.session, p1, &session_80x24.stdout_r);

        if stash {
            assert_eq!(session_80x24.session.stash_pane().unwrap(), p2);
        } else {
            session_80x24.session.remove_pane(p2);
        }
        assert!(
            session_80x24.session.workspace.tabs()[0].panes()[&p1]
                .grid
                .host()
                .sixel_overlay()
                .is_none(),
            "surviving pane's overlay must be dropped when the tree resizes it"
        );
    }

    #[rstest]
    fn runtime_feature_policy_controls_bell_and_notifications(mut session_80x24: TestSession) {
        let p1 = session_80x24.add_nb_pane(420);
        let p2 = session_80x24.split_nb_pane(421, SplitAxis::Horizontal);
        let cfg = crate::config::Config::from_toml(
            Some(
                "[features]\nbell = \"badge-only\"\nnotifications = false\n",
            ),
            None,
        );
        let session = &mut session_80x24.session;
        let stdout_r = &session_80x24.stdout_r;
        session.apply_config(cfg);

        // Prime first watched frame on p2.
        let _ = render_and_drain(session, stdout_r);

        // Active bell on p2 is suppressed by `badge-only`, while notification is dropped.
        feed(p2, session, b"\x07\x1b]9;suppressed\x07");
        let out = render_and_drain(session, stdout_r);
        assert!(!out.contains(&0x07), "badge-only must not forward raw BEL");
        assert!(
            !String::from_utf8_lossy(&out).contains("]777;notify;"),
            "notifications=false must suppress OSC 777"
        );

        // Background bell on p1 still surfaces as a tab badge under `badge-only`.
        feed(p1, session, b"\x07");
        let tabs_json = session.dispatch_command("list-tabs");
        assert!(
            tabs_json.contains(r#""attention":"bell""#),
            "badge-only must still surface inactive bell attention, got {tabs_json}"
        );
    }

    #[rstest]
    fn last_tab_toggles_and_handles_tab_removal(mut session_80x24: TestSession) {
        let session = &mut session_80x24.session;
        let _ = session.new_tab(Some("#2")).unwrap();
        let _ = session.new_tab(Some("#3")).unwrap();
        assert_eq!(session.workspace.active_tab_idx(), 2);

        // Switching to #1 sets prev to #3; last-tab toggles back and forth.
        session.switch_tab(0);
        assert_eq!(session.workspace.active_tab_idx(), 0);
        session.switch_last_tab();
        assert_eq!(session.workspace.active_tab_idx(), 2);
        session.switch_last_tab();
        assert_eq!(session.workspace.active_tab_idx(), 0);

        // Closing the previously active tab (#3) clears stale last-tab target safely.
        assert!(session.close_tab(2));
        assert_eq!(session.workspace.active_tab_idx(), 0);
        session.switch_last_tab();
        assert_eq!(session.workspace.active_tab_idx(), 0);
    }

    #[rstest]
    fn esc_timeout_prevents_alt_binding_false_trigger(mut session_80x24: TestSession) {
        let cfg = crate::config::Config::from_toml(
            Some("[keys]\n\"A-p\" = \"prev-tab\"\n\"A-1\" = \"select-tab-0\"\n"),
            None,
        );
        let session = &mut session_80x24.session;
        session.apply_config(cfg);
        let _ = session.new_tab(Some("#2")).unwrap();
        assert_eq!(session.workspace.active_tab_idx(), 1);

        // Standalone Esc arms the escape timer without switching tabs.
        session.handle_stdin(b"\x1b").unwrap();
        assert!(session.keys.has_pending_esc());
        assert!(session.esc_pending_since.is_some());

        // Simulating elapsed escape-time flushes Esc and keeps subsequent 'p' on tab #2.
        let past = std::time::Instant::now() - std::time::Duration::from_millis(25);
        session.esc_pending_since = Some(past);
        session.handle_stdin(b"p").unwrap();
        assert_eq!(session.workspace.active_tab_idx(), 1);
        assert!(session.keys.is_idle());
        assert!(session.esc_pending_since.is_none());

        // Simultaneous Alt+p in one read still fires prev-tab cleanly.
        session.handle_stdin(b"\x1bp").unwrap();
        assert_eq!(session.workspace.active_tab_idx(), 0);
    }

    #[rstest]
    fn apply_config_updates_theme_and_relayouts_tab_bar_position(mut session_80x24: TestSession) {
        let _p1 = session_80x24.add_nb_pane(430);
        let session = &mut session_80x24.session;

        let cfg = crate::config::Config::from_toml(
            Some("theme = \"light\"\n[ui]\ntab-bar-position = \"top\"\n"),
            None,
        );
        session.apply_config(cfg);
        assert_eq!(session.theme.name, "light");
        assert_eq!(session.tab_bar.position(), crate::ui::tabbar::TabBarPosition::Top);
        assert_eq!(session.workspace.active_pane().unwrap().bound().y, 1);

        let cfg_bottom = crate::config::Config::from_toml(
            Some("theme = \"nord\"\n[ui]\ntab-bar-position = \"bottom\"\n"),
            None,
        );
        session.apply_config(cfg_bottom);
        assert_eq!(session.theme.name, "nord");
        assert_eq!(
            session.tab_bar.position(),
            crate::ui::tabbar::TabBarPosition::Bottom
        );
        assert_eq!(session.workspace.active_pane().unwrap().bound().y, 0);
    }

    #[rstest]
    fn coalesced_mouse_and_keystrokes_in_one_read_are_not_dropped(mut session_80x24: TestSession) {
        let (_p1, pane_r) = session_80x24.add_pane_nb_write(440, Viewport::new(0, 1, 80, 23));
        let session = &mut session_80x24.session;

        // SGR mouse move/click + keystrokes coalesced in one stdin chunk must
        // preserve every mouse event and every keystroke before/after it.
        session
            .handle_stdin(b"x\x1b[<0;10;10Ma\x1b[<0;10;10mb")
            .unwrap();
        let mut buf = [0u8; 32];
        let n = rustix::io::read(&pane_r, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"xab");
    }
}
