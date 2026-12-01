#![feature(portable_simd)]

pub mod bsp;
pub mod cell;
pub mod choose_tree;
pub mod clipboard;
pub mod compositor;
pub mod copy_mode;
pub mod cursor;
pub mod damage;
pub mod ipc;
pub mod keybindings;
pub mod logger;
pub mod mouse;
pub mod osc_7501;
pub mod parser;
pub mod pen;
pub mod pty;
pub mod render_policy;
pub mod ring;
pub mod session;
pub mod simd;
pub mod sink;
pub mod tabbar;
pub mod theme;
pub mod vte;

use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, BorrowedFd};

use calloop::generic::Generic;
use calloop::signals::{Signal, Signals};
use calloop::{EventLoop, Interest, Mode, PostAction};

use crate::bsp::{ResizeDirection, SplitAxis};
use crate::compositor::Viewport;
use crate::ipc::{create_ipc_listener, run_client_command};
use crate::keybindings::{Action, InputEvent, KeyState, TmuxKeybindingEngine};
use crate::mouse::parse_sgr_mouse;
use crate::pty::{TerminalGuard, open_nonblocking_pty, spawn_login_shell};
use crate::render_policy::RenderDecision;
use crate::session::Session;
use crate::tabbar::TabBarPosition;

/// Checks whether `bytes` contains any CSI arrow sequence that would need
/// conversion under DECCKM (cursor key mode). Returns `true` if at least one
/// sequence `\x1b[<A|B|C|D|H|F>` is found, `false` otherwise.
#[inline]
fn contains_cursor_mode_flip(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == 0x1b && bytes[i + 1] == b'[' {
            match bytes[i + 2] {
                b'A' | b'B' | b'C' | b'D' | b'H' | b'F' => return true,
                _ => {}
            }
        }
        i += 1;
    }
    false
}

#[inline]
pub fn adjust_input_for_cursor_mode<'a>(
    bytes: &'a [u8],
    cursor_key_mode: bool,
) -> std::borrow::Cow<'a, [u8]> {
    if !cursor_key_mode || bytes.is_empty() || !contains_cursor_mode_flip(bytes) {
        return std::borrow::Cow::Borrowed(bytes);
    }

    // Conversion required: rebuild the chunk with CSI arrows -> SS3 arrows.
    // Output length always equals input length (3 bytes -> 3 bytes), so one exact
    // allocation with no reallocation.
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 2 < bytes.len() && bytes[i] == 0x1b && bytes[i + 1] == b'[' {
            match bytes[i + 2] {
                b'A' | b'B' | b'C' | b'D' | b'H' | b'F' => {
                    out.push(0x1b);
                    out.push(b'O');
                    out.push(bytes[i + 2]);
                    i += 3;
                    continue;
                }
                _ => {}
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    std::borrow::Cow::Owned(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrowAction {
    Navigate(i32, i32),
    Resize(ResizeDirection, u16),
}

pub fn parse_arrow_sequence(seq: &[u8]) -> Option<ArrowAction> {
    // 1. Shift / Alt / Shift+Alt / Shift+Ctrl + Arrow keys resize active pane (5 cells)
    if seq.starts_with(b"\x1b[1;3A")
        || seq.starts_with(b"\x1b[1;2A")
        || seq.starts_with(b"\x1b[1;4A")
        || seq.starts_with(b"\x1b[1;6A")
    {
        Some(ArrowAction::Resize(ResizeDirection::Up, 5))
    } else if seq.starts_with(b"\x1b[1;3B")
        || seq.starts_with(b"\x1b[1;2B")
        || seq.starts_with(b"\x1b[1;4B")
        || seq.starts_with(b"\x1b[1;6B")
    {
        Some(ArrowAction::Resize(ResizeDirection::Down, 5))
    } else if seq.starts_with(b"\x1b[1;3C")
        || seq.starts_with(b"\x1b[1;2C")
        || seq.starts_with(b"\x1b[1;4C")
        || seq.starts_with(b"\x1b[1;6C")
    {
        Some(ArrowAction::Resize(ResizeDirection::Right, 5))
    } else if seq.starts_with(b"\x1b[1;3D")
        || seq.starts_with(b"\x1b[1;2D")
        || seq.starts_with(b"\x1b[1;4D")
        || seq.starts_with(b"\x1b[1;6D")
    {
        Some(ArrowAction::Resize(ResizeDirection::Left, 5))
    // 2. Plain Arrows, SS3 Mode Arrows, and Ctrl+Arrows navigate active pane focus
    } else if seq.starts_with(b"\x1b[A")
        || seq.starts_with(b"\x1bOA")
        || seq.starts_with(b"\x1b[1;5A")
    {
        Some(ArrowAction::Navigate(0, -1))
    } else if seq.starts_with(b"\x1b[B")
        || seq.starts_with(b"\x1bOB")
        || seq.starts_with(b"\x1b[1;5B")
    {
        Some(ArrowAction::Navigate(0, 1))
    } else if seq.starts_with(b"\x1b[C")
        || seq.starts_with(b"\x1bOC")
        || seq.starts_with(b"\x1b[1;5C")
    {
        Some(ArrowAction::Navigate(1, 0))
    } else if seq.starts_with(b"\x1b[D")
        || seq.starts_with(b"\x1bOD")
        || seq.starts_with(b"\x1b[1;5D")
    {
        Some(ArrowAction::Navigate(-1, 0))
    } else {
        None
    }
}

fn print_help() {
    println!(
        r#"smux - Ultra-fast, lightweight Linux terminal multiplexer

USAGE:
    smux [COMMAND]

COMMANDS:
    (no command)            Launch smux multiplexer session
    focus <TARGET>          Focus pane or tab across the session (by ID, title, or process)
    choose-tree             Open interactive choose-tree UI in active session
    list-tree               List hierarchical tree of tabs and panes as JSON
    list-tabs               List all tabs
    new-tab [TITLE]         Create a new tab
    rename-tab <TITLE>      Rename active tab
    select-tab <ID>         Switch to tab by ID
    close-tab [ID]          Close tab
    list-panes [-a]         List panes (use -a to list across all tabs)
    split-pane [-v|-h]      Split active pane vertically or horizontally
    flip-split              Toggle active split between horizontal and vertical
    swap-pane               Swap active pane with its immediate sibling
    focus-pane <ID>         Focus pane by ID across tabs
    close-pane [ID]         Close pane
    hide-pane [ID]          Hide/stash pane to background (process continues running)
    unhide-pane <ID>        Restore hidden pane to active split or tab
    list-stashed            List all hidden/stashed panes as JSON
    set-theme <THEME>       Set active UI theme (oled, nord, tokyo-night, catppuccin, gruvbox, light, ansi)
    send-keys <KEYS>        Send raw keys to active pane

KEYBINDINGS:
    Ctrl+B w / W            Open interactive choose-tree window, pane & stash selector
    Ctrl+B s / S            Stash active pane into background (restore via Ctrl+B w)
    Ctrl+B r / R / ,        Rename active tab (inline prompt)
    Ctrl+B Space            Toggle active split between Horizontal and Vertical
    Ctrl+B {{ / }}          Swap active pane with sibling pane
    Ctrl+B %                Split pane vertically
    Ctrl+B "                Split pane horizontally
    Ctrl+B c                Create new tab
    Ctrl+B n / p            Next / Previous tab
    Ctrl+B Arrows           Navigate active pane focus (Up / Down / Left / Right)
    Ctrl+B Ctrl+Arrows      Navigate active pane focus (Up / Down / Left / Right)
    Ctrl+B h / j / k / l    Navigate active pane focus
    Ctrl+B o                Cycle active pane focus
    Ctrl+B H / J / K / L    Resize active pane (Left / Down / Up / Right)
    Ctrl+B < / > / +        Resize active pane
    Ctrl+B Alt/Shift+Arrows Resize active pane
    Ctrl+B x                Close active pane
    Ctrl+B [                Enter scrollback / copy mode (Esc or q to exit)
    Mouse Wheel             Scroll buffer history / switch tabs (Row 1)
    Mouse Left Drag         Select text / Drag split border to resize
    Mouse Left Release      Copy selection to Wayland clipboard (OSC 52)
"#
    );
}

fn main() -> io::Result<()> {
    crate::logger::init();
    let args: Vec<String> = std::env::args().skip(1).collect();

    if !args.is_empty() {
        if args[0] == "--help" || args[0] == "-h" || args[0] == "help" {
            print_help();
            return Ok(());
        }

        if let Err(e) = run_client_command(&args) {
            eprintln!("smux client error: {}", e);
            std::process::exit(1);
        }
        return Ok(());
    }

    // 2. Multiplexer Host Mode
    println!("Launching smux...");

    let stdout_fd = rustix::io::dup(rustix::stdio::stdout())?;
    let ws = rustix::termios::tcgetwinsize(rustix::stdio::stdout()).ok();
    let (cols, rows) = ws.map_or((120, 40), |w| {
        (
            if w.ws_col > 0 { w.ws_col } else { 120 },
            if w.ws_row > 0 { w.ws_row } else { 40 },
        )
    });
    let cell_px = ws.as_ref().map_or(
        crate::bsp::CellPx::DEFAULT,
        crate::bsp::CellPx::from_winsize,
    );

    // Setup EventLoop
    let mut event_loop: EventLoop<Session> =
        EventLoop::try_new().map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
    let loop_handle = event_loop.handle();

    // Bind Unix Domain Socket for Control Plane API
    let (ipc_listener, sock_path) = create_ipc_listener()?;
    let ipc_raw_fd = ipc_listener.as_raw_fd();

    // Initialize Root Session
    let mut session = Session::new(
        loop_handle.clone(),
        stdout_fd,
        cols,
        rows,
        sock_path.to_string_lossy().to_string(),
    );
    session.set_cell_px(cell_px);

    log::info!(
        "smux launched: size={}x{}, sock={}",
        cols,
        rows,
        sock_path.display()
    );

    // Initial Login Shell
    let pty_pair = open_nonblocking_pty(cols, rows.saturating_sub(1))?;
    let child_pid = spawn_login_shell(pty_pair.slave, &sock_path.to_string_lossy(), 1, 1, None)?;
    let base_y = if session.tab_bar.position == TabBarPosition::Top {
        1
    } else {
        0
    };
    let viewport = Viewport::new(0, base_y, cols, rows.saturating_sub(1));
    session.add_pane(child_pid, pty_pair.master, viewport)?;

    // Register Host Stdin with calloop
    let stdin_fd = std::io::stdin().as_raw_fd();
    let stdin_source = Generic::new(
        unsafe { BorrowedFd::borrow_raw(stdin_fd) },
        Interest::READ,
        Mode::Level,
    );
    let mut key_engine = TmuxKeybindingEngine::default_tmux();

    loop_handle
        .insert_source(stdin_source, move |_readiness, fd, session| {
            let mut buf = [0u8; 1024];
            let n = match rustix::io::read(fd, &mut buf) {
                Ok(n) if n > 0 => n,
                _ => return Ok(PostAction::Continue),
            };

            log::trace!("stdin read {} bytes: {:?}", n, &buf[..n]);
            let now = std::time::Instant::now();
            session.last_input_at = Some(now);
            session.governor.on_stdin(n, session.pasting, now);

            // Bracketed paste framing (DEC 2004) is consumed FIRST: while a paste
            // is in flight its bytes are data — the keybinding engine, prompts,
            // and mouse sniffing never see them. Returns None when the chunk is
            // untouched (keystroke fast path, zero copy).
            let rewritten: Vec<u8>;
            let bytes: &[u8] = match session.ingest_stdin(&buf[..n]) {
                Some(v) => {
                    if v.is_empty() {
                        return Ok(PostAction::Continue);
                    }
                    rewritten = v;
                    &rewritten
                }
                None => &buf[..n],
            };

            // Check if mouse event
            if bytes.starts_with(b"\x1b[<") {
                if let Some((mouse_evt, _)) = parse_sgr_mouse(bytes) {
                    session.handle_mouse_event(&mouse_evt);
                }
                return Ok(PostAction::Continue);
            }

            // Check if choose-tree menu is open
            if let Some(ref mut tree) = session.choose_tree {
                match bytes {
                    // Navigate Up: Up arrow or k / K
                    b"\x1b[A" | b"k" | b"K" => {
                        tree.move_up();
                        session.needs_render = true;
                        return Ok(PostAction::Continue);
                    }
                    // Navigate Down: Down arrow or j / J
                    b"\x1b[B" | b"j" | b"J" => {
                        tree.move_down();
                        session.needs_render = true;
                        return Ok(PostAction::Continue);
                    }
                    // Jump to top: g or Home
                    b"g" | b"\x1b[H" => {
                        tree.move_top();
                        session.needs_render = true;
                        return Ok(PostAction::Continue);
                    }
                    // Jump to bottom: G or End
                    b"G" | b"\x1b[F" => {
                        tree.move_bottom();
                        session.needs_render = true;
                        return Ok(PostAction::Continue);
                    }
                    // Select: Enter
                    b"\r" | b"\n" => {
                        if let Some(target) = tree.current_target() {
                            session.apply_choose_tree_target(target);
                        } else {
                            session.close_choose_tree();
                        }
                        return Ok(PostAction::Continue);
                    }
                    // Exit without selection: Esc, q, Q, Ctrl+C
                    b"\x1b" | b"q" | b"Q" | b"\x03" => {
                        session.close_choose_tree();
                        return Ok(PostAction::Continue);
                    }
                    // Quick numeric select: 0..=9
                    [b'0'..=b'9'] => {
                        let num = (bytes[0] - b'0') as usize;
                        if let Some(target) = tree.target_for_tab(num) {
                            session.apply_choose_tree_target(target);
                        }
                        return Ok(PostAction::Continue);
                    }
                    _ => {
                        return Ok(PostAction::Continue);
                    }
                }
            }

            // Check if tab renaming prompt is active
            if session.tab_renaming.is_some() {
                match bytes {
                    b"\r" | b"\n" => {
                        let new_title = session.tab_renaming.take().unwrap_or_default();
                        if !new_title.is_empty() {
                            session.tabs[session.active_tab_idx].title = new_title;
                            session.tab_bar_dirty = true;
                            session.update_host_window_title();
                        }
                        session.needs_render = true;
                        return Ok(PostAction::Continue);
                    }
                    b"\x1b" => {
                        session.tab_renaming = None;
                        session.needs_render = true;
                        return Ok(PostAction::Continue);
                    }
                    b"\x08" | b"\x7f" => {
                        if let Some(ref mut input) = session.tab_renaming {
                            input.pop();
                        }
                        session.needs_render = true;
                        return Ok(PostAction::Continue);
                    }
                    _ => {
                        if let Ok(s) = std::str::from_utf8(bytes) {
                            if let Some(ref mut input) = session.tab_renaming {
                                input.push_str(s);
                            }
                            session.needs_render = true;
                            return Ok(PostAction::Continue);
                        }
                    }
                }
            }

            // Check if active pane is in scrollback mode
            let is_scrolled = {
                let active_tab = &session.tabs[session.active_tab_idx];
                active_tab
                    .panes
                    .get(&active_tab.active_pane_id)
                    .map_or(false, |p| p.viewport.scroll_offset > 0)
            };

            // Fast path (tmux/zellij style):
            // When not in scrollback mode, key engine is in normal state, and input does not contain
            // prefix byte (0x02 = Ctrl+B), write the entire chunk atomically to the PTY master.
            // This preserves multi-byte ANSI sequences (Arrow keys, F-keys) for interactive apps like nvtop.
            if !is_scrolled && key_engine.state == KeyState::Normal && !bytes.contains(&key_engine.prefix_byte) {
                let (pane_id, cursor_key_mode) = {
                    let active_tab = &session.tabs[session.active_tab_idx];
                    match active_tab.panes.get(&active_tab.active_pane_id) {
                        Some(pane) => (Some(active_tab.active_pane_id), pane.grid.modes().cursor_key_mode()),
                        None => (None, false),
                    }
                };
                if let Some(pane_id) = pane_id {
                    let adjusted = adjust_input_for_cursor_mode(bytes, cursor_key_mode);
                    session.write_to_pane(pane_id, &adjusted);
                }
                return Ok(PostAction::Continue);
            }

            if is_scrolled {
                let mut copied_text = None;
                {
                    let active_tab = &mut session.tabs[session.active_tab_idx];
                    if let Some(pane) = active_tab.panes.get_mut(&active_tab.active_pane_id) {
                    // Check if search prompt is active in copy mode
                    let is_searching = pane.copy_mode.as_ref().map_or(false, |cm| cm.search_input.is_some());
                    if is_searching {
                        if let Some(cm) = &mut pane.copy_mode {
                            match bytes {
                                b"\r" | b"\n" => {
                                    let query = cm.search_input.take().unwrap_or_default();
                                    if !query.is_empty() {
                                        let head = pane.buffer.head();
                                        let cur_start = head.saturating_sub(pane.viewport.height as usize + pane.viewport.scroll_offset);
                                        if let Some(line) = crate::copy_mode::CopyModeState::find_match_backward(&pane.buffer, &query, cur_start) {
                                            let max_scroll = head.saturating_sub(pane.viewport.height as usize);
                                            let new_offset = head.saturating_sub(line + pane.viewport.height as usize).min(max_scroll);
                                            pane.viewport.scroll_offset = new_offset;
                                            cm.scroll_offset = new_offset;
                                            pane.viewport.damage.mark_all(pane.viewport.height as usize);
                                        }
                                        cm.search_query = Some(query);
                                    }
                                    session.needs_render = true;
                                    return Ok(PostAction::Continue);
                                }
                                b"\x1b" => {
                                    cm.search_input = None;
                                    session.needs_render = true;
                                    return Ok(PostAction::Continue);
                                }
                                b"\x08" | b"\x7f" => {
                                    if let Some(ref mut input) = cm.search_input {
                                        input.pop();
                                    }
                                    session.needs_render = true;
                                    return Ok(PostAction::Continue);
                                }
                                _ => {
                                    if let Ok(s) = std::str::from_utf8(bytes) {
                                        if let Some(ref mut input) = cm.search_input {
                                            input.push_str(s);
                                        }
                                        session.needs_render = true;
                                        return Ok(PostAction::Continue);
                                    }
                                }
                            }
                        }
                    }

                    // Multi-byte navigation in copy mode
                    match bytes {
                        b"\x1b[A" => { pane.scroll_up(1); session.needs_render = true; return Ok(PostAction::Continue); }
                        b"\x1b[B" => { pane.scroll_down(1); session.needs_render = true; return Ok(PostAction::Continue); }
                        b"\x1b[5~" => { pane.scroll_up((pane.viewport.height as usize / 2).max(1)); session.needs_render = true; return Ok(PostAction::Continue); }
                        b"\x1b[6~" => { pane.scroll_down((pane.viewport.height as usize / 2).max(1)); session.needs_render = true; return Ok(PostAction::Continue); }
                        _ => {}
                    }

                    // Single key navigation in copy mode
                    for &byte in bytes {
                        match byte {
                            b'q' | 0x1b => {
                                pane.exit_scrollback();
                                session.needs_render = true;
                                return Ok(PostAction::Continue);
                            }
                            b'k' => {
                                pane.scroll_up(1);
                                session.needs_render = true;
                            }
                            b'j' => {
                                pane.scroll_down(1);
                                session.needs_render = true;
                            }
                            0x15 | b'u' => { // Ctrl+U or u
                                pane.scroll_up((pane.viewport.height as usize / 2).max(1));
                                session.needs_render = true;
                            }
                            0x04 | b'd' => { // Ctrl+D or d
                                pane.scroll_down((pane.viewport.height as usize / 2).max(1));
                                session.needs_render = true;
                            }
                            b'g' => {
                                pane.scroll_up(100000);
                                session.needs_render = true;
                            }
                            b'G' => {
                                pane.exit_scrollback();
                                session.needs_render = true;
                                return Ok(PostAction::Continue);
                            }
                            b'v' | b' ' => {
                                let mut start_sel = None;
                                if let Some(cm) = &mut pane.copy_mode {
                                    if cm.selection_anchor.is_none() {
                                        start_sel = Some((cm.cursor_col, cm.cursor_row));
                                    } else {
                                        cm.clear_selection();
                                    }
                                    session.needs_render = true;
                                }
                                if let Some((col, row)) = start_sel {
                                    let abs_line = pane.viewport_row_to_abs_line(row);
                                    if let Some(cm) = &mut pane.copy_mode {
                                        cm.selection_anchor = Some((col, abs_line));
                                    }
                                }
                            }
                            b'/' => {
                                if let Some(cm) = &mut pane.copy_mode {
                                    cm.search_input = Some(String::new());
                                    session.needs_render = true;
                                }
                            }
                            b'n' => {
                                if let Some(cm) = &mut pane.copy_mode {
                                    if let Some(query) = cm.search_query.clone() {
                                        let head = pane.buffer.head();
                                        let cur_start = head.saturating_sub(pane.viewport.height as usize + pane.viewport.scroll_offset);
                                        if let Some(line) = crate::copy_mode::CopyModeState::find_match_backward(&pane.buffer, &query, cur_start) {
                                            let max_scroll = head.saturating_sub(pane.viewport.height as usize);
                                            let new_offset = head.saturating_sub(line + pane.viewport.height as usize).min(max_scroll);
                                            pane.viewport.scroll_offset = new_offset;
                                            cm.scroll_offset = new_offset;
                                            pane.viewport.damage.mark_all(pane.viewport.height as usize);
                                            session.needs_render = true;
                                        }
                                    }
                                }
                            }
                            b'N' => {
                                if let Some(cm) = &mut pane.copy_mode {
                                    if let Some(query) = cm.search_query.clone() {
                                        let head = pane.buffer.head();
                                        let cur_start = head.saturating_sub(pane.viewport.height as usize + pane.viewport.scroll_offset);
                                        if let Some(line) = crate::copy_mode::CopyModeState::find_match_forward(&pane.buffer, &query, cur_start) {
                                            let max_scroll = head.saturating_sub(pane.viewport.height as usize);
                                            let new_offset = head.saturating_sub(line + pane.viewport.height as usize).min(max_scroll);
                                            pane.viewport.scroll_offset = new_offset;
                                            cm.scroll_offset = new_offset;
                                            pane.viewport.damage.mark_all(pane.viewport.height as usize);
                                            session.needs_render = true;
                                        }
                                    }
                                }
                            }
                            b'y' | b'\r' | b'\n' => {
                                let cur_abs_line = pane.viewport_row_to_abs_line(
                                    pane.copy_mode.as_ref().map_or(0, |cm| cm.cursor_row)
                                );
                                let selection = pane.copy_mode.as_ref().and_then(|cm| {
                                    cm.selection_anchor.map(|anchor| (anchor, (cm.cursor_col, cur_abs_line)))
                                });
                                if let Some((anchor, target)) = selection {
                                    let text = pane.extract_selected_text(anchor, target);
                                    if !text.is_empty() {
                                        copied_text = Some(text);
                                    }
                                }
                                pane.exit_scrollback();
                                session.needs_render = true;
                            }
                            _ => {}
                        }
                    }
                }
                }
                if let Some(text) = copied_text {
                    session.copy_text_to_clipboard(&text);
                }
                return Ok(PostAction::Continue);
            }

            // Intercept Arrow keys for directional pane navigation / resizing:
            // 1) When Prefix is already active (e.g. user pressed Ctrl+B then Arrow Key)
            // 2) When Prefix and Arrow Key arrive in the same packet (e.g. b"\x02\x1b[A" or b"\x02\x1b[1;5A")
            let arrow_candidate = if key_engine.state == KeyState::PrefixActive {
                Some(bytes)
            } else if bytes.starts_with(b"\x02") && bytes.len() > 1 {
                Some(&bytes[1..])
            } else {
                None
            };

            if let Some(seq) = arrow_candidate {
                if let Some(action) = parse_arrow_sequence(seq) {
                    key_engine.state = KeyState::Normal;
                    match action {
                        ArrowAction::Navigate(dx, dy) => session.focus_pane_direction(dx, dy),
                        ArrowAction::Resize(dir, delta) => session.resize_active_pane(dir, delta),
                    }
                    return Ok(PostAction::Continue);
                }
            }

            // Keystroke processing
            let mut pass_buf: Vec<u8> = Vec::with_capacity(bytes.len());
            for &byte in bytes {
                if let Some(event) = key_engine.process_byte(byte) {
                    match event {
                        InputEvent::PassThrough(b) => {
                            pass_buf.push(b);
                        }
                        InputEvent::Execute(action) => {
                            // Flush any accumulated pass-through bytes before executing multiplexer action
                            if !pass_buf.is_empty() {
                                let target = {
                                    let active_tab = &session.tabs[session.active_tab_idx];
                                    active_tab
                                        .panes
                                        .get(&active_tab.active_pane_id)
                                        .map(|pane| {
                                            (
                                                active_tab.active_pane_id,
                                                adjust_input_for_cursor_mode(&pass_buf, pane.grid.modes().cursor_key_mode()),
                                            )
                                        })
                                };
                                if let Some((pane_id, adjusted)) = target {
                                    session.write_to_pane(pane_id, &adjusted);
                                }
                                pass_buf.clear();
                            }

                            match action {
                                Action::SplitVertical => {
                                    let (active_w, active_h) = session.active_pane_size();
                                    let split_w = (active_w.saturating_sub(1) / 2).max(1);
                                    let split_h = active_h;
                                    let cwd = session.active_pane_cwd();
                                    if let Ok(pair) = open_nonblocking_pty(split_w, split_h) {
                                        let active_tab = &session.tabs[session.active_tab_idx];
                                        let new_id = session.next_pane_id;
                                        let child_pid = spawn_login_shell(
                                            pair.slave,
                                            &sock_path.to_string_lossy(),
                                            new_id,
                                            active_tab.id,
                                            cwd.as_deref(),
                                        )?;
                                        let _ = session.split_active_pane(child_pid, SplitAxis::Vertical, pair.master);
                                    }
                                }
                                Action::SplitHorizontal => {
                                    let (active_w, active_h) = session.active_pane_size();
                                    let split_w = active_w;
                                    let split_h = (active_h.saturating_sub(1) / 2).max(1);
                                    let cwd = session.active_pane_cwd();
                                    if let Ok(pair) = open_nonblocking_pty(split_w, split_h) {
                                        let active_tab = &session.tabs[session.active_tab_idx];
                                        let new_id = session.next_pane_id;
                                        let child_pid = spawn_login_shell(
                                            pair.slave,
                                            &sock_path.to_string_lossy(),
                                            new_id,
                                            active_tab.id,
                                            cwd.as_deref(),
                                        )?;
                                        let _ = session.split_active_pane(child_pid, SplitAxis::Horizontal, pair.master);
                                    }
                                }
                                Action::NewTab => {
                                    let _ = session.create_new_tab(None);
                                }
                                Action::CloseTab => {
                                    session.close_tab(session.active_tab_idx);
                                }
                                Action::NextTab => {
                                    let next = (session.active_tab_idx + 1) % session.tabs.len();
                                    session.switch_to_tab(next);
                                }
                                Action::PrevTab => {
                                    let prev = if session.active_tab_idx == 0 {
                                        session.tabs.len().saturating_sub(1)
                                    } else {
                                        session.active_tab_idx - 1
                                    };
                                    session.switch_to_tab(prev);
                                }
                                Action::ClosePane => {
                                    let active_tab = &session.tabs[session.active_tab_idx];
                                    let target = active_tab.active_pane_id;
                                    session.close_pane_and_check_exit(target);
                                }
                                Action::ForceClosePane => {
                                    let active_tab = &session.tabs[session.active_tab_idx];
                                    let target = active_tab.active_pane_id;
                                    session.force_close_pane(target);
                                }
                                Action::Detach => {
                                    session.should_exit = true;
                                }
                                Action::SelectTab(idx) => {
                                    session.switch_to_tab(idx as usize);
                                }
                                Action::FocusNextPane => {
                                    let focus_change = {
                                        let active_tab = &mut session.tabs[session.active_tab_idx];
                                        if active_tab.panes.len() > 1 {
                                            let mut pane_ids: Vec<u32> = active_tab.panes.keys().copied().collect();
                                            pane_ids.sort();
                                            if let Some(pos) = pane_ids.iter().position(|&id| id == active_tab.active_pane_id) {
                                                let prev_id = active_tab.active_pane_id;
                                                let next_pos = (pos + 1) % pane_ids.len();
                                                let next_id = pane_ids[next_pos];
                                                active_tab.active_pane_id = next_id;
                                                Some((prev_id, next_id))
                                            } else {
                                                None
                                            }
                                        } else {
                                            None
                                        }
                                    };
                                    if let Some((prev_id, next_id)) = focus_change {
                                        session.update_pane_focus(prev_id, next_id);
                                        session.needs_render = true;
                                        log::debug!("Switched active pane focus to {}", next_id);
                                    }
                                }
                                Action::FocusPaneLeft => {
                                    session.focus_pane_direction(-1, 0);
                                }
                                Action::FocusPaneRight => {
                                    session.focus_pane_direction(1, 0);
                                }
                                Action::FocusPaneUp => {
                                    session.focus_pane_direction(0, -1);
                                }
                                Action::FocusPaneDown => {
                                    session.focus_pane_direction(0, 1);
                                }
                                Action::ResizePaneLeft => {
                                    session.resize_active_pane(ResizeDirection::Left, 5);
                                }
                                Action::ResizePaneRight => {
                                    session.resize_active_pane(ResizeDirection::Right, 5);
                                }
                                Action::ResizePaneUp => {
                                    session.resize_active_pane(ResizeDirection::Up, 5);
                                }
                                Action::ResizePaneDown => {
                                    session.resize_active_pane(ResizeDirection::Down, 5);
                                }
                                Action::EnterCopyMode => {
                                    let active_tab = &mut session.tabs[session.active_tab_idx];
                                    if let Some(pane) = active_tab.panes.get_mut(&active_tab.active_pane_id) {
                                        pane.scroll_up(1);
                                        session.needs_render = true;
                                    }
                                }
                                Action::ToggleZoom => {
                                    session.toggle_zoom_active_pane();
                                }
                                Action::PasteBuffer => {
                                    if !session.clipboard_buffer.is_empty() {
                                        let content = session.clipboard_buffer.clone();
                                        session.deliver_paste(content.as_bytes());
                                    }
                                }
                                Action::RenameTab => {
                                    session.tab_renaming = Some(String::new());
                                    session.needs_render = true;
                                }
                                Action::ChooseTree => {
                                    session.open_choose_tree();
                                }
                                Action::Redraw => {
                                    session.force_redraw_screen();
                                }
                                Action::StashPane => {
                                    let _ = session.stash_active_pane();
                                }
                                Action::ToggleSplit => {
                                    let _ = session.toggle_active_split_axis();
                                }
                                Action::SwapPane => {
                                    let _ = session.swap_active_pane();
                                }
                            }
                        }
                    }
                }
            }

            if !pass_buf.is_empty() {
                let target = {
                    let active_tab = &session.tabs[session.active_tab_idx];
                    active_tab
                        .panes
                        .get(&active_tab.active_pane_id)
                        .map(|pane| {
                            (
                                active_tab.active_pane_id,
                                adjust_input_for_cursor_mode(&pass_buf, pane.grid.modes().cursor_key_mode()),
                            )
                        })
                };
                if let Some((pane_id, adjusted)) = target {
                    session.write_to_pane(pane_id, &adjusted);
                }
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;

    // Paste-output flusher: a timerfd ticked at 25 ms, armed only while a pane
    // has pending paste output (non-blocking PTY writes that hit EAGAIN).
    // Disarmed (zero interval) whenever drained, so the loop never wakes for it.
    let flush_source = Generic::new(
        session.flush_tfd.try_clone().unwrap(),
        Interest::READ,
        Mode::Level,
    );
    loop_handle
        .insert_source(flush_source, move |_readiness, _fd, session| {
            session.flush_pending_outputs();
            Ok(PostAction::Continue)
        })
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;

    // Register Unix Domain Socket Listener with calloop
    let ipc_source = Generic::new(
        unsafe { BorrowedFd::borrow_raw(ipc_raw_fd) },
        Interest::READ,
        Mode::Level,
    );
    loop_handle
        .insert_source(ipc_source, move |_readiness, _fd, session| {
            while let Ok((mut stream, _)) = ipc_listener.accept() {
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() {
                    let response = session.dispatch_control_command(line.trim());
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.write_all(b"\n");
                }
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;

    // Register SignalFd for SIGWINCH (window resize), SIGCHLD (child exit), SIGINT, SIGTERM
    let signals = Signals::new(&[
        Signal::SIGWINCH,
        Signal::SIGCHLD,
        Signal::SIGINT,
        Signal::SIGTERM,
    ])?;
    loop_handle
        .insert_source(signals, move |event, _metadata, session| {
            match event.signal() {
                Signal::SIGWINCH => {
                    if let Ok(new_ws) = rustix::termios::tcgetwinsize(rustix::stdio::stdout())
                        && new_ws.ws_col > 0
                        && new_ws.ws_row > 0
                    {
                        session.set_cell_px(crate::bsp::CellPx::from_winsize(&new_ws));
                        session.handle_resize(new_ws.ws_col, new_ws.ws_row);
                    }
                }
                Signal::SIGCHLD => {
                    // Reap exited children as a safety net when the PTY master
                    // does not report EOF/EIO (slave held open by background job).
                    session.reap_children();
                }
                _ => {}
            }
        })
        .map_err(|e| io::Error::other(e.to_string()))?;

    // Enter Host Terminal Raw Mode (RAII Exit Guard)
    let _guard = TerminalGuard::enter_raw_mode()?;

    // Initial Render
    session.render_frame()?;
    session.update_host_window_title();

    // Run Event Loop
    loop {
        let recently_active = session
            .last_input_at
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(200));
        let timeout = if session.pty_yielded {
            Some(std::time::Duration::ZERO)
        } else if session.needs_render || recently_active {
            Some(std::time::Duration::from_millis(8))
        } else {
            None
        };
        session.pty_yielded = false;

        event_loop
            .dispatch(timeout, &mut session)
            .map_err(|e| io::Error::other(e.to_string()))?;

        if session.should_exit {
            log::info!("Session should_exit is true, exiting event loop");
            break;
        }

        let is_syncing = session
            .tabs
            .get(session.active_tab_idx)
            .and_then(|t| t.panes.get(&t.active_pane_id))
            .is_some_and(|p| p.grid.modes().sync_output());

        if session.needs_render {
            let now = std::time::Instant::now();
            match session.governor.evaluate(now, is_syncing) {
                RenderDecision::Immediate => {
                    session.render_frame()?;
                    session.governor.on_render_complete(now);
                }
                RenderDecision::BatchDebounced => {
                    // Drain coalesced PTY packets to prevent rendering incomplete frame bursts
                    for _ in 0..16 {
                        let prev_bytes = session.bytes_ingested;
                        event_loop
                            .dispatch(Some(std::time::Duration::ZERO), &mut session)
                            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
                        if session.bytes_ingested == prev_bytes || session.should_exit {
                            break;
                        }
                    }
                    session.render_frame()?;
                    session.governor.on_render_complete(now);
                }
                RenderDecision::Wait => {}
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_adjust_input_for_cursor_mode() {
        // Normal mode (cursor_key_mode = false) preserves input untouched
        let raw = b"\x1b[A\x1b[B\x1b[C\x1b[D";
        assert_eq!(adjust_input_for_cursor_mode(raw, false).as_ref(), raw);

        // Application mode (cursor_key_mode = true) translates to SS3 codes
        assert_eq!(
            adjust_input_for_cursor_mode(b"\x1b[A", true).as_ref(),
            b"\x1bOA"
        );
        assert_eq!(
            adjust_input_for_cursor_mode(b"\x1b[B", true).as_ref(),
            b"\x1bOB"
        );
        assert_eq!(
            adjust_input_for_cursor_mode(b"\x1b[C", true).as_ref(),
            b"\x1bOC"
        );
        assert_eq!(
            adjust_input_for_cursor_mode(b"\x1b[D", true).as_ref(),
            b"\x1bOD"
        );
        assert_eq!(
            adjust_input_for_cursor_mode(b"\x1b[H", true).as_ref(),
            b"\x1bOH"
        );
        assert_eq!(
            adjust_input_for_cursor_mode(b"\x1b[F", true).as_ref(),
            b"\x1bOF"
        );

        // Non-arrow input is preserved even when cursor_key_mode is true
        let text = b"hello world\n";
        assert_eq!(adjust_input_for_cursor_mode(text, true).as_ref(), text);
    }

    #[test]
    fn test_parse_arrow_sequence_navigation_and_resizing() {
        // Plain Arrow Keys -> Navigate
        assert_eq!(
            parse_arrow_sequence(b"\x1b[A"),
            Some(ArrowAction::Navigate(0, -1))
        );
        assert_eq!(
            parse_arrow_sequence(b"\x1b[B"),
            Some(ArrowAction::Navigate(0, 1))
        );
        assert_eq!(
            parse_arrow_sequence(b"\x1b[C"),
            Some(ArrowAction::Navigate(1, 0))
        );
        assert_eq!(
            parse_arrow_sequence(b"\x1b[D"),
            Some(ArrowAction::Navigate(-1, 0))
        );

        // SS3 Mode Arrow Keys -> Navigate
        assert_eq!(
            parse_arrow_sequence(b"\x1bOA"),
            Some(ArrowAction::Navigate(0, -1))
        );
        assert_eq!(
            parse_arrow_sequence(b"\x1bOB"),
            Some(ArrowAction::Navigate(0, 1))
        );
        assert_eq!(
            parse_arrow_sequence(b"\x1bOC"),
            Some(ArrowAction::Navigate(1, 0))
        );
        assert_eq!(
            parse_arrow_sequence(b"\x1bOD"),
            Some(ArrowAction::Navigate(-1, 0))
        );

        // Ctrl + Arrow Keys -> Navigate
        assert_eq!(
            parse_arrow_sequence(b"\x1b[1;5A"),
            Some(ArrowAction::Navigate(0, -1))
        );
        assert_eq!(
            parse_arrow_sequence(b"\x1b[1;5B"),
            Some(ArrowAction::Navigate(0, 1))
        );
        assert_eq!(
            parse_arrow_sequence(b"\x1b[1;5C"),
            Some(ArrowAction::Navigate(1, 0))
        );
        assert_eq!(
            parse_arrow_sequence(b"\x1b[1;5D"),
            Some(ArrowAction::Navigate(-1, 0))
        );

        // Alt / Shift + Arrow Keys -> Resize
        assert_eq!(
            parse_arrow_sequence(b"\x1b[1;3A"),
            Some(ArrowAction::Resize(ResizeDirection::Up, 5))
        );
        assert_eq!(
            parse_arrow_sequence(b"\x1b[1;3B"),
            Some(ArrowAction::Resize(ResizeDirection::Down, 5))
        );
        assert_eq!(
            parse_arrow_sequence(b"\x1b[1;3C"),
            Some(ArrowAction::Resize(ResizeDirection::Right, 5))
        );
        assert_eq!(
            parse_arrow_sequence(b"\x1b[1;3D"),
            Some(ArrowAction::Resize(ResizeDirection::Left, 5))
        );

        assert_eq!(
            parse_arrow_sequence(b"\x1b[1;2A"),
            Some(ArrowAction::Resize(ResizeDirection::Up, 5))
        );
        assert_eq!(
            parse_arrow_sequence(b"\x1b[1;2B"),
            Some(ArrowAction::Resize(ResizeDirection::Down, 5))
        );
        assert_eq!(
            parse_arrow_sequence(b"\x1b[1;2C"),
            Some(ArrowAction::Resize(ResizeDirection::Right, 5))
        );
        assert_eq!(
            parse_arrow_sequence(b"\x1b[1;2D"),
            Some(ArrowAction::Resize(ResizeDirection::Left, 5))
        );

        // Unrelated input -> None
        assert_eq!(parse_arrow_sequence(b"x"), None);
        assert_eq!(parse_arrow_sequence(b""), None);
    }
}
