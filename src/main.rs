#![feature(portable_simd)]

pub mod config;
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

use crate::ui::compositor::Viewport;
use crate::mux::ipc::{create_ipc_listener, run_client_command};
use crate::mux::pty::{TerminalGuard, open_pty, spawn_login_shell};
use crate::ui::scheduler::FlushMode;
use crate::mux::session::Session;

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
    Ctrl+B Tab              Switch to previously active tab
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
    next-tab, prev-tab, last-tab, select-tab-<0-9>, focus-left/right/up/down,
    focus-next-pane, resize-left/right/up/down, toggle-zoom, copy-mode,
    paste-buffer, rename-tab, detach, choose-tree, redraw, stash-pane,
    toggle-split, swap-pane. Malformed entries warn at startup and are skipped.
"#
    );
}

fn run_event_loop(event_loop: &mut EventLoop<Session>, session: &mut Session) -> io::Result<()> {
    loop {
        let timeout = session.next_dispatch_timeout();

        event_loop
            .dispatch(timeout, session)
            .map_err(|e| io::Error::other(e.to_string()))?;

        let now = std::time::Instant::now();
        session.flush_expired_esc(now);

        if session.should_exit() {
            log::info!("Session should_exit is true, exiting event loop");
            break;
        }

        match session.evaluate_render(now) {
            Some(FlushMode::Immediate) => session.finish_render(now)?,
            Some(FlushMode::BatchDebounced) => {
                // Drain coalesced PTY packets to prevent rendering incomplete frame bursts
                for _ in 0..session.batch_drain_iters() {
                    let prev_bytes = session.bytes_ingested();
                    event_loop
                        .dispatch(Some(std::time::Duration::ZERO), session)
                        .map_err(|e| io::Error::other(e.to_string()))?;
                    if session.bytes_ingested() == prev_bytes || session.should_exit() {
                        break;
                    }
                }
                session.finish_render(now)?;
            }
            Some(FlushMode::Wait) | None => {}
        }
    }
    Ok(())
}

fn register_aux_sources(
    loop_handle: &calloop::LoopHandle<'static, Session>,
    session: &Session,
    ipc_listener: Option<std::os::unix::net::UnixListener>,
) -> io::Result<()> {
    // Paste-output flusher: a timerfd ticked at 25 ms, armed only while a pane
    // has pending paste output (non-blocking PTY writes that hit EAGAIN).
    // Disarmed (zero interval) whenever drained, so the loop never wakes for it.
    let flush_source = Generic::new(
        session.clone_paste_flush_fd().expect("clone flush timerfd"),
        Interest::READ,
        Mode::Level,
    );

    loop_handle
        .insert_source(flush_source, move |_readiness, _fd, session| {
            session.flush_pty_writes();
            Ok(PostAction::Continue)
        })
        .map_err(|e| io::Error::other(e.to_string()))?;

    // Register Unix Domain Socket Listener with calloop when IPC is enabled.
    if let Some(ipc_listener) = ipc_listener {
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
    }

    // Register hot-reload inotify watcher for smux.toml / config.toml / keybinds.toml
    if let Some((cfg_fd, mut watcher)) =
        crate::config::ConfigWatcher::open(crate::config::Config::watch_targets())
    {
        let cfg_source = Generic::new(cfg_fd, Interest::READ, Mode::Level);
        loop_handle
            .insert_source(cfg_source, move |_readiness, fd, session| {
                use std::os::fd::AsFd;
                if watcher.poll_changed(fd.as_fd()) {
                    match crate::config::Config::try_load() {
                        Ok(cfg) => {
                            for w in cfg.warnings() {
                                log::warn!("config reload: {w}");
                            }
                            session.apply_config(cfg);
                            log::info!(
                                "Reloaded config (theme={}, tab_bar={:?})",
                                session.theme_name(),
                                session.tab_bar_position()
                            );
                        }
                        Err(errs) => {
                            log::warn!("Skipping invalid config reload: {}", errs.join("; "));
                        }
                    }
                }
                Ok(PostAction::Continue)
            })
            .map_err(|e| io::Error::other(e.to_string()))?;
    }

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
    session.enable_shell_spawn();

    log::info!(
        "smux launched: size={}x{}, sock={}",
        cols,
        rows,
        sock_path.display()
    );

    // Load unified config once (smux.toml / config.toml + keybinds.toml + env)
    // before entering raw mode so any warnings print cleanly first.
    let cfg = crate::config::Config::load();
    for w in cfg.warnings() {
        eprintln!("smux: config: {w}");
    }
    session.apply_config(cfg);

    // Enter Host Terminal Raw Mode (RAII Exit Guard) before spawning the shell
    // so early host keystrokes are captured in raw mode immediately.
    let _guard = TerminalGuard::enter_raw_mode()?;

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

    loop_handle
        .insert_source(stdin_source, move |_readiness, fd, session| {
            let mut buf = [0u8; 1024];
            let n = match rustix::io::read(fd, &mut buf) {
                Ok(n) if n > 0 => n,
                _ => return Ok(PostAction::Continue),
            };
            session.handle_stdin(&buf[..n])?;
            Ok(PostAction::Continue)
        })
        .map_err(|e| io::Error::other(e.to_string()))?;

    register_aux_sources(&loop_handle, &session, ipc_listener)?;

    // Initial Render
    session.render_frame()?;
    session.update_window_title();

    // Run Event Loop
    run_event_loop(&mut event_loop, &mut session)
}
