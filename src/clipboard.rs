use std::io::Write;
use std::process::{Command, Stdio};

/// Generate Wayland OSC 52 escape sequence.
/// foot directly listens to OSC 52 and sets the Wayland compositor clipboard (wl_data_device).
pub fn make_osc_52_wayland(text: &str) -> String {
    let mut encoded = String::new();
    let bytes = text.as_bytes();
    const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = if chunk.len() > 1 { chunk[1] } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] } else { 0 };
        let n = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);
        encoded.push(B64[((n >> 18) & 63) as usize] as char);
        encoded.push(B64[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            encoded.push(B64[((n >> 6) & 63) as usize] as char);
        } else {
            encoded.push('=');
        }
        if chunk.len() > 2 {
            encoded.push(B64[(n & 63) as usize] as char);
        } else {
            encoded.push('=');
        }
    }
    format!("\x1b]52;c;{}\x1b\\", encoded)
}

/// Optional fallback: Pipe text to `wl-copy` if available
pub fn copy_to_wayland_pipe_fallback(text: &str) {
    if let Ok(mut child) = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_osc_52_generation() {
        let seq = make_osc_52_wayland("Hello Wayland!");
        assert_eq!(seq, "\x1b]52;c;SGVsbG8gV2F5bGFuZCE=\x1b\\");
    }
}
