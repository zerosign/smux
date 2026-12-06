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
pub fn create_ipc_listener() -> std::io::Result<(UnixListener, PathBuf)> {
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
    Ok((listener, sock_path))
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
    /// wire format; `dispatch_control_command` consumes the result.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::bsp::SplitAxis;

    #[test]
    fn parses_aliases_into_typed_commands() {
        assert_eq!(
            ControlCommand::parse("choose-tree"),
            Ok(ControlCommand::ChooseTree)
        );
        assert_eq!(
            ControlCommand::parse("select"),
            Ok(ControlCommand::ChooseTree)
        );
        assert_eq!(ControlCommand::parse("tree"), Ok(ControlCommand::ListTree));
        assert_eq!(
            ControlCommand::parse("get-session"),
            Ok(ControlCommand::Session)
        );
        assert_eq!(
            ControlCommand::parse("list-panes -a"),
            Ok(ControlCommand::ListPanes { all: true })
        );
        assert_eq!(
            ControlCommand::parse("list-panes"),
            Ok(ControlCommand::ListPanes { all: false })
        );
        assert_eq!(
            ControlCommand::parse("split-pane -v"),
            Ok(ControlCommand::SplitPane {
                axis: SplitAxis::Horizontal
            })
        );
        assert_eq!(
            ControlCommand::parse("split-pane"),
            Ok(ControlCommand::SplitPane {
                axis: SplitAxis::Vertical
            })
        );
        assert_eq!(
            ControlCommand::parse("rename-tab my  new name"),
            Ok(ControlCommand::RenameTab {
                title: "my new name".into()
            })
        );
        assert_eq!(
            ControlCommand::parse("send-keys echo  hi"),
            Ok(ControlCommand::SendKeys {
                keys: "echo hi".into()
            })
        );
        assert_eq!(
            ControlCommand::parse("new-tab #logs"),
            Ok(ControlCommand::NewTab {
                title: Some("#logs".into())
            })
        );
        assert_eq!(
            ControlCommand::parse("close-tab"),
            Ok(ControlCommand::CloseTab { tab_id: None })
        );
        assert_eq!(
            ControlCommand::parse("close-pane 7"),
            Ok(ControlCommand::ClosePane { pane_id: Some(7) })
        );
        assert_eq!(
            ControlCommand::parse("focus shell"),
            Ok(ControlCommand::Focus {
                query: "shell".into()
            })
        );
    }

    #[test]
    fn arity_and_typing_errors_keep_wire_messages() {
        assert_eq!(ControlCommand::parse("  "), Err(ControlParseError::Empty));
        assert_eq!(
            ControlCommand::parse("rename-tab"),
            Err(ControlParseError::Missing("missing new title"))
        );
        assert_eq!(
            ControlCommand::parse("select-tab"),
            Err(ControlParseError::Missing("missing tab_id"))
        );
        assert_eq!(
            ControlCommand::parse("close-pane abc"),
            Err(ControlParseError::Missing("invalid pane_id"))
        );
        assert_eq!(
            ControlCommand::parse("restore-pane"),
            Err(ControlParseError::Missing("missing or invalid pane_id"))
        );
        assert_eq!(
            ControlCommand::parse("send-keys"),
            Err(ControlParseError::Missing("missing keys"))
        );
        assert_eq!(
            ControlCommand::parse("nope x"),
            Err(ControlParseError::Unknown("nope".into()))
        );
        assert_eq!(
            ControlParseError::Unknown("nope".into()).to_json(),
            r#"{"status":"error","message":"unknown command: nope"}"#
        );
    }
}
