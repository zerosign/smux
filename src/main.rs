#![feature(portable_simd)]

pub mod input;
pub mod layout;
pub mod mux;
pub mod parser;
pub mod term;
pub mod ui;
pub mod vte;

use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, BorrowedFd};

use calloop::generic::Generic;
use calloop::signals::{Signal, Signals};
use calloop::{EventLoop, Interest, Mode, PostAction};

use crate::layout::bsp::{GridSize, ResizeDirection, SplitAxis};
use crate::ui::switcher::SwitcherInput;
use crate::ui::compositor::Viewport;
use crate::input::copy_mode::CopyInput;
use crate::mux::ipc::{create_ipc_listener, run_client_command};
use crate::input::bindings::{Action, InputEvent, KeyEngine};
use crate::input::mouse::parse_sgr_mouse;
use crate::mux::pty::{TerminalGuard, open_pty, spawn_login_shell};
use crate::ui::scheduler::FlushMode;
use crate::mux::session::{InteractionMode, Session};

/// Checks whether `bytes` contains any CSI arrow sequence that would need
/// conversion under DECCKM (cursor key mode). Returns `true` if at least one
/// sequence `\x1b[<A|B|C|D|H|F>` is found, `false` otherwise.
#[inline]
fn has_decckm_toggle(bytes: &[u8]) -> bool {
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
#[must_use]
pub fn rewrite_decckm_keys(
    bytes: &[u8],
    cursor_key_mode: bool,
) -> std::borrow::Cow<'_, [u8]> {
    if !cursor_key_mode || bytes.is_empty() || !has_decckm_toggle(bytes) {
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
    Ctrl+B % / | / \        Split pane vertically
    Ctrl+B " / -            Split pane horizontally
    Ctrl+B c                Create new tab
    Ctrl+B &                Close active tab
    Ctrl+B n / p            Next / Previous tab
    Ctrl+B 0..9             Switch to tab by index
    Ctrl+B Arrows           Navigate active pane focus (Up / Down / Left / Right)
    Ctrl+B Ctrl+Arrows      Navigate active pane focus (Up / Down / Left / Right)
    Ctrl+B h / j / k / l    Navigate active pane focus
    Ctrl+B o                Cycle active pane focus
    Ctrl+B H / J / K / L    Resize active pane (Left / Down / Up / Right)
    Ctrl+B < / > / +        Resize active pane (left / right / down)
    Ctrl+B Alt/Shift+Arrows Resize active pane
    Ctrl+S + Arrows         Resize active pane (plain or modified arrows, no shift needed)
    Ctrl+S Ctrl+S           Send literal Ctrl+S (XOFF) to the child application
    Ctrl+B z                Toggle zoom of active pane
    Ctrl+B x                Force close active pane
    Ctrl+B X                Close active pane
    Ctrl+B [                Enter scrollback / copy mode (Esc or q to exit)
    Ctrl+B ]                Paste copy-mode buffer
    Ctrl+B d                Detach session
    Mouse Wheel             Scroll buffer history / switch tabs (Row 1)
    Mouse Left Drag         Select text / Drag split border to resize
    Mouse Left Release      Copy selection to Wayland clipboard (OSC 52)

CONFIG:
    Bindings are compiled from built-in defaults layered with
    ~/.config/smux/keybinds.toml (or $XDG_CONFIG_HOME/smux/keybinds.toml):

        [settings]
        resize-step = 5              # cells per resize action (1..=100)
        unbind = ["C-b +"]           # remove default bindings

        [keys]
        "C-b q" = "detach"           # add or override bindings
        "C-s Up" = "resize-up"
        "C-b C-S-Right" = "next-tab"

    Key tokens: C-/S-/A- modifier prefixes over named keys
    (Up Down Left Right Home End PgUp PgDn Delete Insert Enter Tab Esc
    Space Backspace) or a single character. Actions: split-vertical,
    split-horizontal, new-tab, close-tab, close-pane, force-close-pane,
    next-tab, prev-tab, select-tab-<0-9>, focus-left/right/up/down,
    focus-next-pane, resize-left/right/up/down, toggle-zoom, copy-mode,
    paste-buffer, rename-tab, detach, choose-tree, redraw, stash-pane,
    toggle-split, swap-pane. Malformed entries warn at startup and are skipped.
"#
    );
}

fn handle_tab_rename_input(session: &mut Session, bytes: &[u8]) {
    match bytes {
        b"\r" | b"\n" => {
            let new_title = match std::mem::take(&mut session.interaction) {
                InteractionMode::RenamingTab(s) => s,
                other => {
                    session.interaction = other;
                    String::new()
                }
            };
            if !new_title.is_empty() {
                session.workspace.tabs[session.workspace.active_tab_idx].title = new_title;
                session.tab_bar.mark_dirty();
                session.update_window_title();
            }
            session.needs_render = true;
        }
        b"\x1b" => {
            session.interaction = InteractionMode::Normal;
            session.needs_render = true;
        }
        b"\x08" | b"\x7f" => {
            if let InteractionMode::RenamingTab(ref mut input) = session.interaction {
                input.pop();
            }
            session.needs_render = true;
        }
        _ => {
            // Never inject raw control/escape sequences (arrows, modified arrows,
            // Ctrl+S, Alt+key) into the title: swallow them while renaming.
            if bytes.iter().any(|b| *b < 0x20 || *b == 0x7f) {
                session.needs_render = true;
                return;
            }
            if let Ok(s) = std::str::from_utf8(bytes) {
                if let InteractionMode::RenamingTab(ref mut input) = session.interaction {
                    input.push_str(s);
                }
                session.needs_render = true;
            }
        }
    }
}

fn split_pane(
    session: &mut Session,
    sock_path: &std::path::Path,
    axis: SplitAxis,
) -> io::Result<()> {
    let (active_w, active_h) = session.active_pane_size();
    let size = axis.second_pane_size(GridSize::new(active_w as usize, active_h as usize));
    let cwd = session.active_pane_cwd();
    if let Ok(pair) = open_pty(size) {
        let active_tab = &session.workspace.tabs[session.workspace.active_tab_idx];
        let new_id = session.workspace.next_pane_id;
        let child_pid = spawn_login_shell(
            pair.slave,
            &sock_path.to_string_lossy(),
            new_id,
            active_tab.id,
            cwd.as_deref(),
        )?;
        let _ = session.split_pane(child_pid, axis, pair.master);
    }
    Ok(())
}

fn execute_action(
    session: &mut Session,
    action: Action,
    sock_path: &std::path::Path,
    resize_step: u16,
) -> io::Result<()> {
    match action {
        Action::SplitVertical => split_pane(session, sock_path, SplitAxis::Vertical)?,
        Action::SplitHorizontal => split_pane(session, sock_path, SplitAxis::Horizontal)?,
        Action::NewTab => {
            let _ = session.new_tab(None);
        }
        Action::CloseTab => {
            let _ = session.close_tab(session.workspace.active_tab_idx);
        }
        Action::NextTab => {
            let next = session.workspace.next_tab_idx();
            session.switch_tab(next);
        }
        Action::PrevTab => {
            let prev = session.workspace.prev_tab_idx();
            session.switch_tab(prev);
        }
        Action::ClosePane => {
            let target = session.workspace.tabs[session.workspace.active_tab_idx].active_pane_id;
            session.remove_pane(target);
        }
        Action::ForceClosePane => {
            let target = session.workspace.tabs[session.workspace.active_tab_idx].active_pane_id;
            session.force_close_pane(target);
        }
        Action::Detach => session.should_exit = true,
        Action::SelectTab(idx) => session.switch_tab(idx as usize),
        Action::FocusNextPane => {
            let focus_change = {
                let active_tab = &mut session.workspace.tabs[session.workspace.active_tab_idx];
                if active_tab.panes.len() > 1 {
                    let mut pane_ids: Vec<u32> = active_tab.panes.keys().copied().collect();
                    pane_ids.sort_unstable();
                    pane_ids
                        .iter()
                        .position(|&id| id == active_tab.active_pane_id)
                        .map(|pos| {
                            let prev_id = active_tab.active_pane_id;
                            let next_id = pane_ids[(pos + 1) % pane_ids.len()];
                            active_tab.active_pane_id = next_id;
                            (prev_id, next_id)
                        })
                } else {
                    None
                }
            };
            if let Some((prev_id, next_id)) = focus_change {
                session.update_pane_focus(prev_id, next_id);
                session.needs_render = true;
                log::debug!("Switched active pane focus to {next_id}");
            }
        }
        Action::FocusPaneLeft => session.focus_direction(-1, 0),
        Action::FocusPaneRight => session.focus_direction(1, 0),
        Action::FocusPaneUp => session.focus_direction(0, -1),
        Action::FocusPaneDown => session.focus_direction(0, 1),
        Action::ResizePaneLeft => session.resize_pane(ResizeDirection::Left, resize_step),
        Action::ResizePaneRight => session.resize_pane(ResizeDirection::Right, resize_step),
        Action::ResizePaneUp => session.resize_pane(ResizeDirection::Up, resize_step),
        Action::ResizePaneDown => session.resize_pane(ResizeDirection::Down, resize_step),
        Action::EnterCopyMode => {
            let active_tab = &mut session.workspace.tabs[session.workspace.active_tab_idx];
            if let Some(pane) = active_tab.panes.get_mut(&active_tab.active_pane_id) {
                pane.scroll_up(1);
                session.needs_render = true;
            }
        }
        Action::ToggleZoom => session.toggle_zoom(),
        Action::PasteBuffer => {
            if !session.clipboard.is_empty() {
                let content = session.clipboard.text().as_bytes().to_vec();
                session.deliver_paste(&content);
            }
        }
        Action::RenameTab => {
            session.interaction = InteractionMode::RenamingTab(String::new());
            session.needs_render = true;
        }
        Action::ChooseTree => session.open_switcher(),
        Action::Redraw => session.redraw(),
        Action::StashPane => {
            let _ = session.stash_pane();
        }
        Action::ToggleSplit => {
            let _ = session.flip_split();
        }
        Action::SwapPane => {
            let _ = session.swap_pane();
        }
        Action::SendLiteral(b) => {
            let pane_id = session.workspace.tabs[session.workspace.active_tab_idx].active_pane_id;
            session.write_to_pane(pane_id, &[b]);
        }
    }
    Ok(())
}

fn handle_scrollback_input(session: &mut Session, key_engine: &mut KeyEngine, bytes: &[u8]) {
    key_engine.reset();
    // Scrollback/copy-mode keymap is owned by copy_mode.rs
    // (docs/65); only Session effects remain here.
    let outcome = {
        let active_tab = &mut session.workspace.tabs[session.workspace.active_tab_idx];
        match active_tab.panes.get_mut(&active_tab.active_pane_id) {
            Some(pane) => pane.route_copy_input(bytes),
            None => CopyInput::Nothing,
        }
    };
    match outcome {
        CopyInput::Render | CopyInput::Exit => session.needs_render = true,
        CopyInput::CopyAndExit(text) => {
            session.needs_render = true;
            session.copy_to_clipboard(&text);
        }
        CopyInput::Nothing => {}
    }
}

fn handle_interaction_input(
    session: &mut Session,
    key_engine: &mut KeyEngine,
    bytes: &[u8],
) -> bool {
    match session.interaction {
        InteractionMode::Switcher(ref mut switcher) => {
            match switcher.handle_input(bytes) {
                SwitcherInput::Render => session.needs_render = true,
                SwitcherInput::Select(target) => session.select_switcher_target(target),
                SwitcherInput::Close => session.close_switcher(),
                SwitcherInput::Swallow => {}
            }
            true
        }
        InteractionMode::RenamingTab(_) => {
            key_engine.reset();
            handle_tab_rename_input(session, bytes);
            true
        }
        InteractionMode::Normal | InteractionMode::DraggingSplit(_) => false,
    }
}

fn handle_stdin_bytes(
    session: &mut Session,
    key_engine: &mut KeyEngine,
    sock_path: &std::path::Path,
    raw: &[u8],
) -> io::Result<()> {
    log::trace!("stdin read {} bytes: {:?}", raw.len(), raw);
    let now = std::time::Instant::now();
    session.last_input_at = Some(now);
    session
        .scheduler
        .on_stdin(raw.len(), session.paste.in_paste(), now);

    // Bracketed paste framing (DEC 2004) is consumed FIRST: while a paste
    // is in flight its bytes are data — the keybinding engine, prompts,
    // and mouse sniffing never see them. Returns None when the chunk is
    // untouched (keystroke fast path, zero copy).
    let rewritten: Vec<u8>;
    let bytes: &[u8] = match session.ingest_stdin(raw) {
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
            session.handle_mouse(&mouse_evt);
        }
        return Ok(());
    }

    if handle_interaction_input(session, key_engine, bytes) {
        return Ok(());
    }

    let is_scrolled = {
        let active_tab = &session.workspace.tabs[session.workspace.active_tab_idx];
        active_tab
            .panes
            .get(&active_tab.active_pane_id)
            .is_some_and(|p| p.viewport.scroll_offset > 0)
    };

    if !is_scrolled && key_engine.is_idle() && !key_engine.touches_root(bytes) {
        let (pane_id, cursor_key_mode) = {
            let active_tab = &session.workspace.tabs[session.workspace.active_tab_idx];
            match active_tab.panes.get(&active_tab.active_pane_id) {
                Some(pane) => (
                    Some(active_tab.active_pane_id),
                    pane.grid.modes().cursor_key_mode(),
                ),
                None => (None, false),
            }
        };
        if let Some(pane_id) = pane_id {
            let adjusted = rewrite_decckm_keys(bytes, cursor_key_mode);
            session.write_to_pane(pane_id, &adjusted);
        }
        return Ok(());
    }

    if is_scrolled {
        handle_scrollback_input(session, key_engine, bytes);
        return Ok(());
    }

    let mut pass_buf: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut exec_actions: Vec<Action> = Vec::new();
    for &byte in bytes {
        key_engine.process_byte(byte, |ev| match ev {
            InputEvent::PassThrough(b) => pass_buf.push(b),
            InputEvent::Execute(a) => exec_actions.push(a),
        });
    }
    if !pass_buf.is_empty() {
        let target = {
            let active_tab = &session.workspace.tabs[session.workspace.active_tab_idx];
            active_tab
                .panes
                .get(&active_tab.active_pane_id)
                .map(|pane| {
                    (
                        active_tab.active_pane_id,
                        rewrite_decckm_keys(
                            &pass_buf,
                            pane.grid.modes().cursor_key_mode(),
                        ),
                    )
                })
        };
        if let Some((pane_id, adjusted)) = target {
            session.write_to_pane(pane_id, &adjusted);
        }
    }

    for action in exec_actions {
        execute_action(session, action, sock_path, key_engine.resize_step)?;
    }
    Ok(())
}

fn run_event_loop(event_loop: &mut EventLoop<Session>, session: &mut Session) -> io::Result<()> {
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
            .dispatch(timeout, session)
            .map_err(|e| io::Error::other(e.to_string()))?;

        if session.should_exit {
            log::info!("Session should_exit is true, exiting event loop");
            break;
        }

        let is_syncing = session
            .workspace
            .tabs
            .get(session.workspace.active_tab_idx)
            .and_then(|t| t.panes.get(&t.active_pane_id))
            .is_some_and(|p| p.grid.modes().sync_output());

        if session.needs_render {
            let now = std::time::Instant::now();
            match session.scheduler.evaluate(now, is_syncing) {
                FlushMode::Immediate => {
                    session.render_frame()?;
                    session.scheduler.on_render_complete(now);
                }
                FlushMode::BatchDebounced => {
                    // Drain coalesced PTY packets to prevent rendering incomplete frame bursts
                    for _ in 0..16 {
                        let prev_bytes = session.bytes_ingested;
                        event_loop
                            .dispatch(Some(std::time::Duration::ZERO), session)
                            .map_err(|e| io::Error::other(e.to_string()))?;
                        if session.bytes_ingested == prev_bytes || session.should_exit {
                            break;
                        }
                    }
                    session.render_frame()?;
                    session.scheduler.on_render_complete(now);
                }
                FlushMode::Wait => {}
            }
        }
    }
    Ok(())
}

fn register_aux_sources(
    loop_handle: &calloop::LoopHandle<'static, Session>,
    session: &Session,
    ipc_listener: std::os::unix::net::UnixListener,
) -> io::Result<()> {
    // Paste-output flusher: a timerfd ticked at 25 ms, armed only while a pane
    // has pending paste output (non-blocking PTY writes that hit EAGAIN).
    // Disarmed (zero interval) whenever drained, so the loop never wakes for it.
    let flush_source = Generic::new(
        session.paste.try_clone_flush_fd().expect("clone flush timerfd"),
        Interest::READ,
        Mode::Level,
    );
    loop_handle
        .insert_source(flush_source, move |_readiness, _fd, session| {
            session.flush_pty_writes();
            Ok(PostAction::Continue)
        })
        .map_err(|e| io::Error::other(e.to_string()))?;

    // Register Unix Domain Socket Listener with calloop
    let ipc_raw_fd = ipc_listener.as_raw_fd();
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
                    let response = session.dispatch_command(line.trim());
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.write_all(b"\n");
                }
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| io::Error::other(e.to_string()))?;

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
                        session.set_cell_px(crate::layout::bsp::CellPx::from_winsize(&new_ws));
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

    Ok(())
}

fn init_logger() {
    let mut builder = env_logger::Builder::from_default_env();
    // Default to /tmp/smux.log if SMUX_LOG_FILE is not set to "stderr"
    let target_path =
        std::env::var("SMUX_LOG_FILE").unwrap_or_else(|_| "/tmp/smux.log".to_string());
    if target_path != "stderr"
        && let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&target_path)
    {
        builder.target(env_logger::Target::Pipe(Box::new(file)));
    }
    let _ = builder.try_init();
}

fn main() -> io::Result<()> {
    init_logger();
    let args: Vec<String> = std::env::args().skip(1).collect();

    if !args.is_empty() {
        if args[0] == "--help" || args[0] == "-h" || args[0] == "help" {
            print_help();
            return Ok(());
        }

        if let Err(e) = run_client_command(&args) {
            eprintln!("smux client error: {e}");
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
        crate::layout::bsp::CellPx::DEFAULT,
        crate::layout::bsp::CellPx::from_winsize,
    );

    // Setup EventLoop
    let mut event_loop: EventLoop<Session> =
        EventLoop::try_new().map_err(|e| io::Error::other(e.to_string()))?;
    let loop_handle = event_loop.handle();

    // Bind Unix Domain Socket for Control Plane API
    let (ipc_listener, sock_path) = create_ipc_listener()?;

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

    // Initial Login Shell — pane geometry comes from the same screen split
    // the renderer and the tab bar use (no local `rows - 1` / `base_y`).
    let workspace = session.workspace_rect();
    let pty_pair = open_pty(workspace.grid_size())?;
    let child_pid = spawn_login_shell(pty_pair.slave, &sock_path.to_string_lossy(), 1, 1, None)?;
    let viewport = Viewport::new(workspace.x, workspace.y, workspace.width, workspace.height);
    session.add_pane(child_pid, pty_pair.master, viewport)?;

    // Register Host Stdin with calloop
    let stdin_fd = std::io::stdin().as_raw_fd();
    let stdin_source = Generic::new(
        unsafe { BorrowedFd::borrow_raw(stdin_fd) },
        Interest::READ,
        Mode::Level,
    );
    // Compile the binding trie once from built-in defaults layered with
    // $XDG_CONFIG_HOME/smux/keybinds.toml (when present). Problems surface as
    // startup warnings; the session always launches with a usable keymap.
    let (mut key_engine, keybind_warnings) = KeyEngine::load();
    for w in keybind_warnings {
        eprintln!("smux: keybindings: {w}");
    }

    let stdin_sock_path = sock_path;
    loop_handle
        .insert_source(stdin_source, move |_readiness, fd, session| {
            let mut buf = [0u8; 1024];
            let n = match rustix::io::read(fd, &mut buf) {
                Ok(n) if n > 0 => n,
                _ => return Ok(PostAction::Continue),
            };
            handle_stdin_bytes(session, &mut key_engine, &stdin_sock_path, &buf[..n])?;
            Ok(PostAction::Continue)
        })
        .map_err(|e| io::Error::other(e.to_string()))?;

    register_aux_sources(&loop_handle, &session, ipc_listener)?;

    // Enter Host Terminal Raw Mode (RAII Exit Guard)
    let _guard = TerminalGuard::enter_raw_mode()?;

    // Initial Render
    session.render_frame()?;
    session.update_window_title();

    // Run Event Loop
    run_event_loop(&mut event_loop, &mut session)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rewrite_decckm_keys() {
        // Normal mode (cursor_key_mode = false) preserves input untouched
        let raw = b"\x1b[A\x1b[B\x1b[C\x1b[D";
        assert_eq!(rewrite_decckm_keys(raw, false).as_ref(), raw);

        // Application mode (cursor_key_mode = true) translates to SS3 codes
        assert_eq!(
            rewrite_decckm_keys(b"\x1b[A", true).as_ref(),
            b"\x1bOA"
        );
        assert_eq!(
            rewrite_decckm_keys(b"\x1b[B", true).as_ref(),
            b"\x1bOB"
        );
        assert_eq!(
            rewrite_decckm_keys(b"\x1b[C", true).as_ref(),
            b"\x1bOC"
        );
        assert_eq!(
            rewrite_decckm_keys(b"\x1b[D", true).as_ref(),
            b"\x1bOD"
        );
        assert_eq!(
            rewrite_decckm_keys(b"\x1b[H", true).as_ref(),
            b"\x1bOH"
        );
        assert_eq!(
            rewrite_decckm_keys(b"\x1b[F", true).as_ref(),
            b"\x1bOF"
        );

        // Non-arrow input is preserved even when cursor_key_mode is true
        let text = b"hello world\n";
        assert_eq!(rewrite_decckm_keys(text, true).as_ref(), text);
    }
}
