# Control Plane IPC (`mux/ipc.rs`)

`smux` exposes a single-threaded, line-delimited Unix domain socket control plane at `$XDG_RUNTIME_DIR/smux/smux-$PID.sock` (exported to child shells as `$SMUX_SOCK`, alongside `$SMUX_PANE_ID` and `$SMUX_TAB_ID`).

## Wire Protocol

- **Request**: one UTF-8 command line terminated by `\n`.
- **Response**: one JSON line terminated by `\n`.
- **CLI dual-mode**: Running `smux <subcommand> [args]` connects to `$SMUX_SOCK`, forwards the command, and prints the JSON reply.
- **Parse once**: `ControlCommand::parse` tokenizes and validates arguments before `Session::dispatch_command` executes lock-free with `&mut Session`.
- **Compile-time gating**: Building without `--features ipc` (or `--no-default-features`) swaps `mux/ipc.rs` to an inline no-op seam.
- **Shared mutations**: Structural operations (`split-pane`, etc.) share helpers on `Session` (`Session::spawn_split`) and `PaneVisit` / `TabPanes` deterministic ordering rather than duplicating orchestration across IPC and keybindings.

## Supported Commands

| Command | Aliases | Description |
| :--- | :--- | :--- |
| `list-tabs` | `lt` | List tabs, titles, active state, and attention glyphs |
| `list-tree` | `tree` | Hierarchical JSON tree of session metadata, tabs, panes, and attention |
| `list-panes [-a]` | `lp` | List active-tab (or all `-a`) panes with geometry and process info |
| `get-session` | `session` | Return `HostInfo` (`pid`, `terminal_pid`, `tty`) |
| `new-tab [title]` | `nt` | Create a new tab and spawn a login shell |
| `select-tab <id>` | `st` | Switch to tab by ID |
| `rename-tab <title>` | `rt` | Rename the active tab and update outer window title |
| `close-tab [id]` | `ct` | Close active or specified tab |
| `split-pane [--vertical\|--horizontal]` | `split-v`, `split-h` | Split the active pane |
| `focus <query>` | `focus-pane` | Focus by pane ID, tab ID, tab title, or process name |
| `close-pane [id]` | `cp` | Close active or specified pane |
| `hide-pane` / `unhide-pane <id>` | `stash-pane`, `restore-pane` | Stash or restore background panes |
| `list-stashed` | `ls` | List stashed panes and origin tab IDs |
| `flip-split` / `swap-pane` | `toggle-split`, `swap` | Flip split axis or swap sibling panes |
| `choose-tree` | `switcher` | Open the interactive `PaneSwitcher` overlay |
| `set-theme <name>` | `theme` | Switch theme (`tokyo-night`, `light`, `catppuccin`, `gruvbox`, `nord`, `ansi`) |
| `send-keys <text>` | `sk` | Write key payload + `\r` to the active pane |
