use std::io::Write;
use std::process::{Command, Stdio};

/// Encode raw bytes as standard Base64 with `=` padding (3 bytes -> 4 6-bit chars).
fn encode_base64(bytes: &[u8]) -> String {
    const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let packed = (b0 << 16) | (b1 << 8) | b2;
        encoded.push(B64[((packed >> 18) & 0x3F) as usize] as char);
        encoded.push(B64[((packed >> 12) & 0x3F) as usize] as char);
        encoded.push(if chunk.len() > 1 {
            B64[((packed >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        encoded.push(if chunk.len() > 2 {
            B64[(packed & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    encoded
}

/// Generate Wayland OSC 52 escape sequence.
/// foot directly listens to OSC 52 and sets the Wayland compositor clipboard (`wl_data_device`).
#[must_use]
pub fn make_osc_52_wayland(text: &str) -> String {
    format!("\x1b]52;c;{}\x1b\\", encode_base64(text.as_bytes()))
}

/// Optional fallback: Pipe text to `wl-copy` if available
pub fn copy_to_wayland_pipe_fallback(text: &str) {
    if let Ok(mut child) = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        && let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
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
