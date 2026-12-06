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
pub fn osc_52(text: &str) -> String {
    format!("\x1b]52;c;{}\x1b\\", encode_base64(text.as_bytes()))
}

/// Optional fallback: Pipe text to `wl-copy` if available
pub fn wl_copy(text: &str) {
    if let Ok(mut child) = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(text.as_bytes());
    }
}

/// Owns the session's internal clipboard buffer and Wayland/OSC 52 export.
#[derive(Default)]
pub struct Clipboard {
    buffer: String,
}

impl Clipboard {
    #[must_use]
    pub fn text(&self) -> &str {
        &self.buffer
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    /// Stores `text` in the internal buffer, triggers the Wayland fallback,
    /// and returns the OSC 52 escape sequence to emit to the outer terminal.
    pub fn copy(&mut self, text: &str) -> Option<String> {
        if text.is_empty() {
            return None;
        }
        self.buffer = text.to_string();
        wl_copy(text);
        Some(osc_52(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_osc_52_generation() {
        let seq = osc_52("Hello Wayland!");
        assert_eq!(seq, "\x1b]52;c;SGVsbG8gV2F5bGFuZCE=\x1b\\");
    }
}
