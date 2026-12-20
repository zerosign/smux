#[cfg(feature = "ipc")]
mod imp {
use crate::layout::bsp::SplitAxis;
use crate::mux::session::Session;
use crate::mux::tab::TabPanes;
use crate::mux::workspace::{FocusMatch, PaneVisit};

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

#[must_use]
pub fn get_socket_path() -> PathBuf {
    if let Ok(sock) = std::env::var("SMUX_SOCK") {
        return PathBuf::from(sock);
    }
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    let dir = PathBuf::from(runtime_dir).join("smux");
    let _ = std::fs::create_dir_all(&dir);

    // If client command is querying from outside, look for an active smux session socket
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let mut socks: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.extension().is_some_and(|ext| ext == "sock")
                    && p.file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with("smux-"))
            })
            .collect();
        socks.sort();
        if let Some(latest) = socks.pop() {
            return latest;
        }
    }

    dir.join(format!("smux-{}.sock", std::process::id()))
}

/// Binds the non-blocking Unix domain socket listener for the control plane API.
///
/// # Errors
/// Returns an `io::Error` if binding the socket path or setting `O_NONBLOCK` fails.
pub fn create_ipc_listener() -> std::io::Result<(Option<UnixListener>, PathBuf)> {
    let sock_path = if let Ok(sock) = std::env::var("SMUX_SOCK") {
        PathBuf::from(sock)
    } else {
        let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
        let dir = PathBuf::from(runtime_dir).join("smux");
        let _ = std::fs::create_dir_all(&dir);
        dir.join(format!("smux-{}.sock", std::process::id()))
    };
    let _ = std::fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path)?;
    listener.set_nonblocking(true)?;
    Ok((Some(listener), sock_path))
}

/// Parse failure at the socket boundary. The messages are the wire contract
/// (`{"status":"error","message":...}`), so they live next to the grammar.
#[derive(Debug, PartialEq, Eq)]
pub enum ControlParseError {
    Empty,
    /// Arity/shape error; the payload is the exact message the client gets.
    Missing(&'static str),
    Unknown(String),
}

impl ControlParseError {
    #[must_use]
    pub fn to_json(&self) -> String {
        match self {
            ControlParseError::Empty => {
                r#"{"status":"error","message":"empty command"}"#.to_string()
            }
            ControlParseError::Missing(msg) => {
                format!(r#"{{"status":"error","message":"{msg}"}}"#)
            }
            ControlParseError::Unknown(name) => {
                format!(r#"{{"status":"error","message":"unknown command: {name}"}}"#)
            }
        }
    }
}

/// One control-plane command, parsed once (docs/65 Rule 3). Handlers match on
/// this type and never re-tokenize the raw line; alias spellings are resolved
/// here, arguments are typed here, and arity errors become
/// [`ControlParseError`] before any session state is touched.
///
/// `Option` fields carry *absent* (not invalid) arguments where the handler
/// has a meaningful default (`new-tab` title, `close-tab`/`close-pane`
/// target). A present-but-malformed numeric id is a parse error, preserving
/// the exact wire messages.
#[derive(Debug, PartialEq, Eq)]
pub enum ControlCommand {
    ListTabs,
    NewTab { title: Option<String> },
    RenameTab { title: String },
    SelectTab { tab_id: Option<u32> },
    CloseTab { tab_id: Option<u32> },
    ChooseTree,
    ListTree,
    Session,
    ListPanes { all: bool },
    SplitPane { axis: crate::layout::bsp::SplitAxis },
    Focus { query: String },
    ClosePane { pane_id: Option<u32> },
    StashPane,
    RestorePane { pane_id: u32 },
    FlipSplit,
    SwapPane,
    ListStashed,
    SetTheme { name: String },
    SendKeys { keys: String },
}

impl ControlCommand {
    /// Parse a trimmed control line. This is the ONLY place that splits the
    /// wire format; `dispatch_command` consumes the result.
    ///
    /// # Errors
    /// Returns [`ControlParseError::Empty`] on blank input, [`ControlParseError::Missing`]
    /// when a required operand is omitted, or [`ControlParseError::Unknown`] for an unrecognized verb.
    pub fn parse(cmd_line: &str) -> Result<Self, ControlParseError> {
        let parts: Vec<&str> = cmd_line.split_whitespace().collect();
        let Some(&name) = parts.first() else {
            return Err(ControlParseError::Empty);
        };
        let cmd = match name {
            "list-tabs" => ControlCommand::ListTabs,
            "new-tab" => ControlCommand::NewTab {
                title: parts.get(1).map(|s| (*s).to_string()),
            },
            "rename-tab" => ControlCommand::RenameTab {
                title: match parts.get(1) {
                    Some(_) => parts[1..].join(" "),
                    None => return Err(ControlParseError::Missing("missing new title")),
                },
            },
            "select-tab" => ControlCommand::SelectTab {
                tab_id: match parts.get(1) {
                    Some(raw) => raw.parse::<u32>().ok(),
                    None => return Err(ControlParseError::Missing("missing tab_id")),
                },
            },
            "close-tab" => ControlCommand::CloseTab {
                tab_id: match parts.get(1) {
                    Some(raw) => Some(
                        raw.parse::<u32>()
                            .map_err(|_| ControlParseError::Missing("tab not found"))?,
                    ),
                    None => None,
                },
            },
            "choose-tree" | "select" => ControlCommand::ChooseTree,
            "list-tree" | "tree" => ControlCommand::ListTree,
            "session" | "get-session" => ControlCommand::Session,
            "list-panes" => ControlCommand::ListPanes {
                all: parts.iter().any(|p| *p == "-a" || *p == "--all"),
            },
            "split-pane" => ControlCommand::SplitPane {
                axis: if parts.get(1) == Some(&"-v") {
                    crate::layout::bsp::SplitAxis::Horizontal
                } else {
                    crate::layout::bsp::SplitAxis::Vertical
                },
            },
            "focus" | "focus-pane" => ControlCommand::Focus {
                query: match parts.get(1) {
                    Some(q) => (*q).to_string(),
                    None => {
                        return Err(ControlParseError::Missing(
                            "missing target (pane id, tab id, or process/title)",
                        ));
                    }
                },
            },
            "close-pane" => ControlCommand::ClosePane {
                pane_id: match parts.get(1) {
                    Some(raw) => Some(
                        raw.parse::<u32>()
                            .map_err(|_| ControlParseError::Missing("invalid pane_id"))?,
                    ),
                    None => None,
                },
            },
            "hide-pane" | "stash-pane" => ControlCommand::StashPane,
            "unhide-pane" | "restore-pane" => ControlCommand::RestorePane {
                pane_id: parts
                    .get(1)
                    .and_then(|s| s.parse::<u32>().ok())
                    .ok_or(ControlParseError::Missing("missing or invalid pane_id"))?,
            },
            "flip-split" | "toggle-split" => ControlCommand::FlipSplit,
            "swap-pane" => ControlCommand::SwapPane,
            "list-stashed" => ControlCommand::ListStashed,
            "set-theme" => ControlCommand::SetTheme {
                name: parts.get(1).map_or_default(|s| (*s).to_string()),
            },
            "send-keys" => ControlCommand::SendKeys {
                keys: match parts.get(1) {
                    Some(_) => parts[1..].join(" "),
                    None => return Err(ControlParseError::Missing("missing keys")),
                },
            },
            other => return Err(ControlParseError::Unknown(other.to_string())),
        };
        Ok(cmd)
    }
}

/// Connects to the running `smux` control socket, sends `cmd_args`, and prints the JSON response.
///
/// # Errors
/// Returns an `io::Error` if connecting to the socket, writing the command, or reading the reply fails.
pub fn run_client_command(cmd_args: &[String]) -> std::io::Result<()> {
    let sock_path = get_socket_path();
    let mut stream = UnixStream::connect(&sock_path).map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            format!(
                "Cannot connect to smux socket at {}: {e}",
                sock_path.display()
            ),
        )
    })?;

    let cmd_line = cmd_args.join(" ");
    stream.write_all(cmd_line.as_bytes())?;
    stream.write_all(b"\n")?;

    let mut reader = BufReader::new(stream);
    let mut response = String::new();
    reader.read_line(&mut response)?;

    print!("{response}");
    Ok(())
}

impl Session {
    fn cmd_list_tabs(&self) -> String {
        let signals = self.attention.tabs(&self.workspace);
        let mut list = Vec::new();
        for (idx, tab) in self.workspace.tabs().iter().enumerate() {
            let active = self.workspace.is_active_tab(tab.id);
            let att = signals
                .get(idx)
                .copied()
                .flatten()
                .map_or_else(|| "null".to_string(), |a| format!(r#""{}""#, a.as_str()));
            list.push(format!(
                r#"{{"id":{},"title":"{}","active":{},"attention":{}}}"#,
                tab.id, tab.title, active, att
            ));
        }
        format!(r#"{{"status":"ok","tabs":[{}]}}"#, list.join(","))
    }

    fn cmd_list_tree(&self) -> String {
        let mut tabs_json = Vec::new();
        for tab in self.workspace.tabs() {
            let active_tab = self.workspace.is_active_tab(tab.id);
            let mut panes_json = Vec::new();
            for pane in tab.ordered_panes() {
                let proc_name =
                    pane.pty.process_name().unwrap_or_else(|| "shell".to_string());
                let att = self
                    .attention
                    .pane(pane)
                    .map_or_else(|| "null".to_string(), |a| format!(r#""{}""#, a.as_str()));
                panes_json.push(format!(
                    r#"{{"id":{},"active":{},"process":"{}","width":{},"height":{},"attention":{}}}"#,
                    pane.id,
                    pane.id == tab.active_pane_id(),
                    proc_name,
                    pane.bound().width,
                    pane.bound().height,
                    att
                ));
            }
            tabs_json.push(format!(
                r#"{{"id":{},"title":"{}","active":{},"panes":[{}]}}"#,
                tab.id,
                tab.title,
                active_tab,
                panes_json.join(",")
            ));
        }
        let meta = self.host.json_fields();
        format!(
            r#"{{"status":"ok",{meta},"session":{{{meta}}},"tree":[{}]}}"#,
            tabs_json.join(",")
        )
    }

    fn cmd_list_panes(&self, all: bool) -> String {
        let mut list = Vec::new();
        if all {
            for tab in self.workspace.tabs() {
                let is_active_tab = self.workspace.is_active_tab(tab.id);
                for pane in tab.ordered_panes() {
                    let proc_name = pane.pty.process_name()
                        .unwrap_or_else(|| "shell".to_string());
                    list.push(format!(
                        r#"{{"id":{},"tab_id":{},"process":"{}","x":{},"y":{},"width":{},"height":{},"active":{}}}"#,
                        pane.id,
                        tab.id,
                        proc_name,
                        pane.bound().x,
                        pane.bound().y,
                        pane.bound().width,
                        pane.bound().height,
                        is_active_tab && pane.id == tab.active_pane_id(),
                    ));
                }
            }
        } else {
            let active_tab = self.workspace.active_tab();
            for (id, pane) in active_tab.panes() {
                list.push(format!(
                    r#"{{"id":{},"x":{},"y":{},"width":{},"height":{},"active":{},"bytes":{},"cursor_col":{},"cursor_row":{}}}"#,
                    id,
                    pane.bound().x,
                    pane.bound().y,
                    pane.bound().width,
                    pane.bound().height,
                    *id == active_tab.active_pane_id(),
                    self.bytes_ingested,
                    pane.grid.cursor_col(),
                    pane.grid.cursor_row(),
                ));
            }
        }
        let meta = self.host.json_fields();
        format!(
            r#"{{"status":"ok",{meta},"session":{{{meta}}},"panes":[{}]}}"#,
            list.join(",")
        )
    }

    fn cmd_split_pane(&mut self, axis: SplitAxis) -> String {
        match self.spawn_split(axis) {
            Ok(id) => format!(r#"{{"status":"ok","pane_id":{id}}}"#),
            Err(e) => format!(r#"{{"status":"error","message":"{e}"}}"#),
        }
    }

    fn cmd_focus(&mut self, query: &str) -> String {
        match self.focus_target(query) {
            Ok(FocusMatch::Pane { pane_id, tab_id, .. }) => {
                format!(r#"{{"status":"ok","focused_pane":{pane_id},"tab_id":{tab_id}}}"#)
            }
            Ok(FocusMatch::Tab { tab_id, .. }) => {
                format!(r#"{{"status":"ok","focused_tab":{tab_id}}}"#)
            }
            Ok(FocusMatch::Process {
                pane_id,
                tab_id,
                process,
                ..
            }) => format!(
                r#"{{"status":"ok","focused_pane":{pane_id},"process":"{process}","tab_id":{tab_id}}}"#
            ),
            Err(msg) => format!(r#"{{"status":"error","message":"{msg}"}}"#),
        }
    }

    fn cmd_set_theme(&mut self, name: &str) -> String {
        match self.set_theme(name) {
            Ok(theme_name) => format!(r#"{{"status":"ok","theme":"{theme_name}"}}"#),
            Err(msg) => format!(r#"{{"status":"error","message":"{msg}"}}"#),
        }
    }

    fn cmd_close_tab(&mut self, tab_id: Option<u32>) -> String {
        match self.close_tab_by_id(tab_id) {
            Ok(()) => r#"{"status":"ok"}"#.to_string(),
            Err(msg) => format!(r#"{{"status":"error","message":"{msg}"}}"#),
        }
    }

    fn cmd_list_stashed(&self) -> String {
        let mut list = Vec::new();
        for (&pid, stashed) in self.workspace.stashed() {
            let proc_name = stashed.pane.pty.process_name()
                .unwrap_or_else(|| "task".to_string());
            list.push(format!(
                r#"{{"id":{},"process":"{}","origin_tab_id":{},"stashed_secs_ago":{}}}"#,
                pid,
                proc_name,
                stashed.origin_tab_id,
                stashed.stashed_at.elapsed().as_secs()
            ));
        }
        format!(r#"{{"status":"ok","stashed_panes":[{}]}}"#, list.join(","))
    }

    /// Dispatch one line of the control plane. docs/65 Rule 3 at the socket
    /// boundary: [`ControlCommand::parse`] tokenizes once; the handlers below
    /// only ever see typed fields, so no branch re-inspects raw input.
    pub fn dispatch_command(&mut self, cmd_line: &str) -> String {
        let cmd = match ControlCommand::parse(cmd_line) {
            Ok(cmd) => cmd,
            Err(err) => return err.to_json(),
        };

        match cmd {
            ControlCommand::ListTabs => self.cmd_list_tabs(),
            ControlCommand::NewTab { title } => match self.new_tab(title.as_deref()) {
                Ok(new_id) => format!(r#"{{"status":"ok","tab_id":{new_id}}}"#),
                Err(e) => format!(r#"{{"status":"error","message":"{e}"}}"#),
            },
            ControlCommand::RenameTab { title } => {
                self.rename_active_tab(title.clone());
                format!(r#"{{"status":"ok","title":"{title}"}}"#)
            }
            ControlCommand::SelectTab { tab_id } => {
                if tab_id.is_some_and(|id| self.select_tab_by_id(id)) {
                    r#"{"status":"ok"}"#.to_string()
                } else {
                    r#"{"status":"error","message":"tab not found"}"#.to_string()
                }
            }
            ControlCommand::CloseTab { tab_id } => self.cmd_close_tab(tab_id),
            ControlCommand::ChooseTree => {
                self.open_switcher();
                r#"{"status":"ok","message":"choose-tree opened"}"#.to_string()
            }
            ControlCommand::ListTree => self.cmd_list_tree(),
            ControlCommand::Session => {
                let meta = self.host.json_fields();
                format!(r#"{{"status":"ok",{meta},"session":{{{meta}}}}}"#)
            }
            ControlCommand::ListPanes { all } => self.cmd_list_panes(all),
            ControlCommand::SplitPane { axis } => self.cmd_split_pane(axis),
            ControlCommand::Focus { query } => self.cmd_focus(&query),
            ControlCommand::ClosePane { pane_id } => {
                let pid = pane_id.unwrap_or_else(|| self.workspace.active_tab().active_pane_id());
                self.remove_pane(pid);
                format!(r#"{{"status":"ok","closed_pane":{pid}}}"#)
            }
            ControlCommand::StashPane => match self.stash_pane() {
                Ok(pid) => format!(r#"{{"status":"ok","stashed_pane":{pid}}}"#),
                Err(e) => format!(r#"{{"status":"error","message":"{e}"}}"#),
            },
            ControlCommand::RestorePane { pane_id } => match self.restore_pane(pane_id) {
                Ok(p) => format!(r#"{{"status":"ok","restored_pane":{p}}}"#),
                Err(e) => format!(r#"{{"status":"error","message":"{e}"}}"#),
            },
            ControlCommand::FlipSplit => match self.flip_split() {
                Ok(new_axis) => format!(r#"{{"status":"ok","new_axis":"{new_axis:?}"}}"#),
                Err(e) => format!(r#"{{"status":"error","message":"{e}"}}"#),
            },
            ControlCommand::SwapPane => match self.swap_pane() {
                Ok(()) => r#"{"status":"ok","message":"swapped sibling panes"}"#.to_string(),
                Err(e) => format!(r#"{{"status":"error","message":"{e}"}}"#),
            },
            ControlCommand::ListStashed => self.cmd_list_stashed(),
            ControlCommand::SetTheme { name } => self.cmd_set_theme(&name),
            ControlCommand::SendKeys { keys } => {
                if let Some(pane) = self.workspace.active_pane() {
                    let _ = rustix::io::write(&pane.pty.master, keys.as_bytes());
                    let _ = rustix::io::write(&pane.pty.master, b"\r");
                    return r#"{"status":"ok"}"#.to_string();
                }
                r#"{"status":"error","message":"active pane not found"}"#.to_string()
            }
        }
    }
}

#[cfg(all(test, feature = "ipc"))]
mod tests {
    use super::*;
    use crate::layout::bsp::SplitAxis;

    #[rstest::rstest]
    #[case::choose_tree("choose-tree", ControlCommand::ChooseTree)]
    #[case::select_alias("select", ControlCommand::ChooseTree)]
    #[case::tree_alias("tree", ControlCommand::ListTree)]
    #[case::session_alias("get-session", ControlCommand::Session)]
    #[case::list_panes_all("list-panes -a", ControlCommand::ListPanes { all: true })]
    #[case::list_panes("list-panes", ControlCommand::ListPanes { all: false })]
    #[case::split_horizontal("split-pane -v", ControlCommand::SplitPane { axis: SplitAxis::Horizontal })]
    #[case::split_vertical("split-pane", ControlCommand::SplitPane { axis: SplitAxis::Vertical })]
    #[case::rename_tab("rename-tab my  new name", ControlCommand::RenameTab { title: "my new name".into() })]
    #[case::send_keys("send-keys echo  hi", ControlCommand::SendKeys { keys: "echo hi".into() })]
    #[case::new_tab("new-tab #logs", ControlCommand::NewTab { title: Some("#logs".into()) })]
    #[case::close_tab("close-tab", ControlCommand::CloseTab { tab_id: None })]
    #[case::close_pane("close-pane 7", ControlCommand::ClosePane { pane_id: Some(7) })]
    #[case::focus("focus shell", ControlCommand::Focus { query: "shell".into() })]
    fn parses_aliases_into_typed_commands(#[case] input: &str, #[case] expected: ControlCommand) {
        assert_eq!(ControlCommand::parse(input), Ok(expected));
    }

    #[rstest::rstest]
    #[case::empty("  ", ControlParseError::Empty)]
    #[case::rename_tab("rename-tab", ControlParseError::Missing("missing new title"))]
    #[case::select_tab("select-tab", ControlParseError::Missing("missing tab_id"))]
    #[case::close_pane("close-pane abc", ControlParseError::Missing("invalid pane_id"))]
    #[case::restore_pane("restore-pane", ControlParseError::Missing("missing or invalid pane_id"))]
    #[case::send_keys("send-keys", ControlParseError::Missing("missing keys"))]
    #[case::unknown("nope x", ControlParseError::Unknown("nope".into()))]
    fn arity_and_typing_errors_keep_wire_messages(
        #[case] input: &str,
        #[case] expected: ControlParseError,
    ) {
        assert_eq!(ControlCommand::parse(input), Err(expected));
    }

    #[test]
    fn unknown_command_wire_json() {
        assert_eq!(
            ControlParseError::Unknown("nope".into()).to_json(),
            r#"{"status":"error","message":"unknown command: nope"}"#
        );
    }
}
}

#[cfg(feature = "ipc")]
pub use imp::{create_ipc_listener, run_client_command};

#[cfg(not(feature = "ipc"))]
mod noop {
    use crate::mux::session::Session;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;

    pub fn create_ipc_listener() -> std::io::Result<(Option<UnixListener>, PathBuf)> {
        Ok((None, PathBuf::new()))
    }

    pub fn run_client_command(_: &[String]) -> std::io::Result<()> {
        Err(std::io::Error::other("ipc feature disabled at compile time"))
    }

    impl Session {
        #[inline]
        pub fn dispatch_command(&mut self, _: &str) -> String {
            r#"{"status":"error","message":"ipc disabled"}"#.to_string()
        }
    }
}

#[cfg(not(feature = "ipc"))]
pub use noop::{create_ipc_listener, run_client_command};
