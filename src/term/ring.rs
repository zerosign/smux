use std::io;
use std::ptr::NonNull;

use rustix::fs::{MemfdFlags, ftruncate, memfd_create};
use rustix::mm::{Advice, MapFlags, ProtFlags, madvise, mmap, mmap_anonymous, munmap};

use crate::term::cell::TerminalCell;

/// Double-mapped virtual circular ring buffer.
/// Maps physical memory twice contiguously into virtual address space,
/// enabling O(1) zero-copy circular history without branches or memmove.
pub struct Buffer {
    ptr: NonNull<TerminalCell>,
    capacity_lines: usize,
    cols: usize,
    line_bytes: usize,
    total_bytes: usize,
    head: usize,
}

unsafe impl Send for Buffer {}
unsafe impl Sync for Buffer {}

impl Buffer {
    /// Allocates a double-mapped virtual ring buffer backed by `memfd_create`.
    ///
    /// # Errors
    /// Returns an `io::Error` if `memfd_create`, `ftruncate`, or `mmap` fails.
    ///
    /// # Panics
    /// Panics if the anonymous reservation `mmap` succeeds yet returns a null pointer.
    pub fn new(capacity_lines: usize, cols: usize) -> io::Result<Self> {
        let page_size = 4096;
        let raw_line_bytes = cols * std::mem::size_of::<TerminalCell>();
        let line_bytes = (raw_line_bytes + 63) & !63;
        let raw_total = capacity_lines * line_bytes;
        let total_bytes = (raw_total + page_size - 1) & !(page_size - 1);

        let name = c"smux_history";
        let mfd =
            memfd_create(name, MemfdFlags::CLOEXEC).map_err(|e| io::Error::other(e.to_string()))?;

        ftruncate(&mfd, total_bytes as u64).map_err(|e| io::Error::other(e.to_string()))?;

        let reserve_ptr = unsafe {
            mmap_anonymous(
                std::ptr::null_mut(),
                total_bytes * 2,
                ProtFlags::empty(),
                MapFlags::PRIVATE,
            )
            .map_err(|e| io::Error::other(e.to_string()))?
        };

        let _m1 = unsafe {
            mmap(
                reserve_ptr,
                total_bytes,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED | MapFlags::FIXED,
                &mfd,
                0,
            )
            .map_err(|e| io::Error::other(e.to_string()))?
        };

        // Preserve `reserve_ptr`'s allocation provenance across the 2x virtual reservation.
        let second_addr = unsafe { reserve_ptr.byte_add(total_bytes) };
        let _m2 = unsafe {
            mmap(
                second_addr,
                total_bytes,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED | MapFlags::FIXED,
                &mfd,
                0,
            )
            .map_err(|e| io::Error::other(e.to_string()))?
        };

        Ok(Self {
            ptr: NonNull::new(reserve_ptr.cast()).unwrap(),
            capacity_lines,
            cols,
            line_bytes,
            total_bytes,
            head: 0,
        })
    }

    #[inline]
    pub fn clear(&mut self) {
        self.head = 0;
    }

    #[inline]
    pub fn append_line(&mut self, cells: &[TerminalCell]) {
        let line_idx = self.head % self.capacity_lines;
        let offset = line_idx * (self.line_bytes / std::mem::size_of::<TerminalCell>());
        unsafe {
            let dest = self.ptr.as_ptr().add(offset);
            let count = cells.len().min(self.cols);
            std::ptr::copy_nonoverlapping(cells.as_ptr(), dest, count);
            if count < self.cols {
                let empty = TerminalCell::default();
                for i in count..self.cols {
                    std::ptr::write(dest.add(i), empty);
                }
            }
        }
        self.head += 1;
    }

    #[inline]
    #[must_use]
    pub fn line(&self, line_idx: usize) -> &[TerminalCell] {
        let norm_idx = line_idx % self.capacity_lines;
        let offset = norm_idx * (self.line_bytes / std::mem::size_of::<TerminalCell>());
        unsafe {
            let src = self.ptr.as_ptr().add(offset);
            std::slice::from_raw_parts(src, self.cols)
        }
    }

    #[inline]
    pub fn line_mut(&mut self, line_idx: usize) -> &mut [TerminalCell] {
        let norm_idx = line_idx % self.capacity_lines;
        let offset = norm_idx * (self.line_bytes / std::mem::size_of::<TerminalCell>());
        unsafe {
            let src = self.ptr.as_ptr().add(offset);
            std::slice::from_raw_parts_mut(src, self.cols)
        }
    }

    /// Advises the kernel with `MADV_DONTNEED` for `inactive_lines` worth of whole pages.
    ///
    /// # Errors
    /// Returns an `io::Error` if `madvise` fails.
    pub fn reclaim_inactive_memory(&self, inactive_lines: usize) -> io::Result<()> {
        let pages_to_reclaim = (inactive_lines * self.line_bytes) / 4096;
        if pages_to_reclaim == 0 {
            return Ok(());
        }
        let bytes = pages_to_reclaim * 4096;
        unsafe {
            madvise(self.ptr.as_ptr().cast(), bytes, Advice::LinuxDontNeed)
                .map_err(|e| io::Error::other(e.to_string()))?;
        }
        Ok(())
    }

    #[must_use]
    pub fn head(&self) -> usize {
        self.head
    }

    #[must_use]
    pub fn capacity_lines(&self) -> usize {
        self.capacity_lines
    }

    #[must_use]
    pub fn cols(&self) -> usize {
        self.cols
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe {
            let _ = munmap(self.ptr.as_ptr().cast(), self.total_bytes * 2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_virtual_ring_linear_wrapping() {
        let capacity = 100;
        let cols = 80;
        let mut buffer = Buffer::new(capacity, cols).unwrap();

        for i in 0..150u32 {
            let mut line = vec![TerminalCell::default(); cols];
            line[0].codepoint = i;
            buffer.append_line(&line);
        }

        assert_eq!(buffer.head(), 150);
        let line = buffer.line(149);
        assert_eq!(line[0].codepoint, 149);

        // Line 50 in ring corresponds to index 150 - 100 = 50
        let line_old = buffer.line(50);
        assert_eq!(line_old[0].codepoint, 50);

        // Verify madvise
        assert!(buffer.reclaim_inactive_memory(20).is_ok());
    }
}
