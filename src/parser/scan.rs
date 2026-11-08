//! SIMD / SWAR printable ASCII scanner for terminal stream ingestion.
//!
//! Scans contiguous slices of bytes to find runs of printable 7-bit ASCII characters
//! (`0x20..=0x7E`). These characters can be blitted directly into the terminal grid
//! in bulk, bypassing the state machine, branch table, and Unicode decoders.

const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
const LOW_SEVEN: u64 = 0x7F7F_7F7F_7F7F_7F7F;
const OFFSET_60: u64 = 0x6060_6060_6060_6060;
const ONES: u64 = 0x0101_0101_0101_0101;

/// Checks an 8-byte chunk for any byte outside the printable ASCII range `0x20..=0x7E`.
/// Returns a bitmask where the high bit of each non-ASCII byte is set.
#[inline(always)]
fn check_non_ascii_u64(chunk: u64) -> u64 {
    // 1. Any byte with high bit set (>= 0x80, e.g. UTF-8 multi-byte lead)
    let has_high = chunk & HIGH_BITS;

    // 2. Any byte < 0x20 (control character, including ESC 0x1b, \n, \r, \t)
    // For b < 32, (b + 96) < 128, so bit 7 is 0.
    let below_20 = (!((chunk & LOW_SEVEN).wrapping_add(OFFSET_60))) & HIGH_BITS;

    // 3. Any byte == 0x7F (DEL)
    let diff = chunk ^ LOW_SEVEN;
    let is_7f = diff.wrapping_sub(ONES) & !diff & HIGH_BITS;

    has_high | below_20 | is_7f
}

/// Scans a byte slice and returns the length of the leading contiguous run
/// of printable ASCII characters (`0x20..=0x7E`).
#[inline(always)]
pub fn scan_ascii_run(bytes: &[u8]) -> usize {
    let mut i = 0;
    let len = bytes.len();

    // Fast SWAR 8-byte word processing
    while i + 8 <= len {
        // Read 8 bytes natively in little-endian
        let chunk = u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        let mask = check_non_ascii_u64(chunk);
        if mask != 0 {
            // First non-ASCII byte index in little-endian word:
            let offset = (mask.trailing_zeros() / 8) as usize;
            return i + offset;
        }
        i += 8;
    }

    // Scalar fallback for remaining 0..7 trailing bytes
    while i < len {
        let b = bytes[i];
        if b < 0x20 || b > 0x7E {
            break;
        }
        i += 1;
    }

    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ascii_scan_pure_ascii() {
        let text = b"Hello World 12345! This is a test string.";
        assert_eq!(scan_ascii_run(text), text.len());
    }

    #[test]
    fn test_ascii_scan_with_escape() {
        let text = b"Hello\x1b[31mWorld";
        assert_eq!(scan_ascii_run(text), 5);
    }

    #[test]
    fn test_ascii_scan_with_newline() {
        let text = b"Row 1\nRow 2";
        assert_eq!(scan_ascii_run(text), 5);
    }

    #[test]
    fn test_ascii_scan_with_carriage_return() {
        let text = b"Progress: 10%\rProgress: 20%";
        assert_eq!(scan_ascii_run(text), 13);
    }

    #[test]
    fn test_ascii_scan_with_utf8() {
        // '🦀' is [0xF0, 0x9F, 0xA6, 0x80]
        let text = "Rust 🦀 Crab".as_bytes();
        assert_eq!(scan_ascii_run(text), 5);
    }

    #[test]
    fn test_ascii_scan_boundary_del() {
        let text = b"abc\x7Fdef";
        assert_eq!(scan_ascii_run(text), 3);
    }
}
