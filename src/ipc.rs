use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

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
                p.extension().map_or(false, |ext| ext == "sock")
                    && p.file_name()
                        .map_or(false, |name| name.to_string_lossy().starts_with("smux-"))
            })
            .collect();
        socks.sort();
        if let Some(latest) = socks.pop() {
            return latest;
        }
    }

    dir.join(format!("smux-{}.sock", std::process::id()))
}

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

pub fn run_client_command(cmd_args: &[String]) -> std::io::Result<()> {
    let sock_path = get_socket_path();
    let mut stream = UnixStream::connect(&sock_path).map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            format!("Cannot connect to smux socket at {:?}: {}", sock_path, e),
        )
    })?;

    let cmd_line = cmd_args.join(" ");
    stream.write_all(cmd_line.as_bytes())?;
    stream.write_all(b"\n")?;

    let mut reader = BufReader::new(stream);
    let mut response = String::new();
    reader.read_line(&mut response)?;

    print!("{}", response);
    Ok(())
}
