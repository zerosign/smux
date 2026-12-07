//! Explicit `std::simd` printable ASCII scanner for terminal stream ingestion.
//!
//! Scans contiguous byte slices to find runs of printable 7-bit ASCII characters
//! (`0x20..=0x7E`). Uses runtime-dispatched 256-bit AVX2 (`u8x32`) when supported
//! by the CPU, 128-bit SSE2 (`u8x16`) as the baseline vector path, and a scalar
//! loop for the remaining tail bytes.

use std::simd::cmp::{SimdPartialEq, SimdPartialOrd};
use std::simd::{Simd, u8x16, u8x32};

#[inline]
fn scan_ascii_run_16(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    let min_ascii = u8x16::splat(0x20);
    let max_ascii = u8x16::splat(0x7E);

    while i + 16 <= len {
        let chunk = Simd::<u8, 16>::from_slice(&bytes[i..i + 16]);
        let invalid = chunk.simd_lt(min_ascii) | chunk.simd_gt(max_ascii);
        let mask = invalid.to_bitmask();
        if mask != 0 {
            return i + mask.trailing_zeros() as usize;
        }
        i += 16;
    }

    while i < len {
        let b = bytes[i];
        if !(0x20..=0x7E).contains(&b) {
            break;
        }
        i += 1;
    }

    i
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn scan_ascii_run_avx2(bytes: &[u8]) -> usize {
    let mut i = 0;
    let len = bytes.len();
    let min_ascii = u8x32::splat(0x20);
    let max_ascii = u8x32::splat(0x7E);

    while i + 32 <= len {
        let chunk = Simd::<u8, 32>::from_slice(&bytes[i..i + 32]);
        let invalid = chunk.simd_lt(min_ascii) | chunk.simd_gt(max_ascii);
        let mask = invalid.to_bitmask();
        if mask != 0 {
            return i + mask.trailing_zeros() as usize;
        }
        i += 32;
    }

    scan_ascii_run_16(bytes, i)
}

/// Scans a byte slice and returns the length of the leading contiguous run
/// of printable ASCII characters (`0x20..=0x7E`).
#[inline]
#[must_use]
pub fn scan_ascii_run(bytes: &[u8]) -> usize {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if bytes.len() >= 32 && std::is_x86_feature_detected!("avx2") {
            // SAFETY: Guarded by `is_x86_feature_detected!("avx2")`.
            return unsafe { scan_ascii_run_avx2(bytes) };
        }
    }

    scan_ascii_run_16(bytes, 0)
}

#[inline]
fn scan_non_control_run_16(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    let min_printable = u8x16::splat(0x20);
    let del = u8x16::splat(0x7F);

    while i + 16 <= len {
        let chunk = Simd::<u8, 16>::from_slice(&bytes[i..i + 16]);
        let invalid = chunk.simd_lt(min_printable) | chunk.simd_eq(del);
        let mask = invalid.to_bitmask();
        if mask != 0 {
            return i + mask.trailing_zeros() as usize;
        }
        i += 16;
    }

    while i < len {
        let b = bytes[i];
        if b < 0x20 || b == 0x7F {
            break;
        }
        i += 1;
    }

    i
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn scan_non_control_run_avx2(bytes: &[u8]) -> usize {
    let mut i = 0;
    let len = bytes.len();
    let min_printable = u8x32::splat(0x20);
    let del = u8x32::splat(0x7F);

    while i + 32 <= len {
        let chunk = Simd::<u8, 32>::from_slice(&bytes[i..i + 32]);
        let invalid = chunk.simd_lt(min_printable) | chunk.simd_eq(del);
        let mask = invalid.to_bitmask();
        if mask != 0 {
            return i + mask.trailing_zeros() as usize;
        }
        i += 32;
    }

    scan_non_control_run_16(bytes, i)
}

/// Scans a byte slice and returns the length of the leading contiguous run
/// of non-control bytes (`b >= 0x20 && b != 0x7F`), spanning both ASCII and UTF-8.
#[inline]
#[must_use]
pub fn scan_non_control_run(bytes: &[u8]) -> usize {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if bytes.len() >= 32 && std::is_x86_feature_detected!("avx2") {
            // SAFETY: Guarded by `is_x86_feature_detected!("avx2")`.
            return unsafe { scan_non_control_run_avx2(bytes) };
        }
    }

    scan_non_control_run_16(bytes, 0)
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

    #[test]
    fn test_ascii_scan_long_avx2_and_sse2_boundaries() {
        let mut buf = vec![b'A'; 100];
        assert_eq!(scan_ascii_run(&buf), 100);

        for pos in [0, 15, 16, 17, 31, 32, 33, 63, 64, 99] {
            buf.fill(b'A');
            buf[pos] = 0x1b;
            assert_eq!(scan_ascii_run(&buf), pos, "failed at pos {pos}");
        }
    }

    #[test]
    fn test_non_control_scan_spans_utf8_until_ctrl() {
        let text = "Hello 🦀 世界\x1b[0m".as_bytes();
        let expected = "Hello 🦀 世界".len();
        assert_eq!(scan_non_control_run(text), expected);

        let mut long = "🦀".repeat(20).into_bytes(); // 80 bytes
        let cut = long.len();
        long.extend_from_slice(b"\nnext");
        assert_eq!(scan_non_control_run(&long), cut);
    }
}
