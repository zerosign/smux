use std::ffi::CStr;
use std::io;
use std::num::NonZeroUsize;
use std::ptr::NonNull;

use nix::sys::memfd::{memfd_create, MFdFlags};
use nix::sys::mman::{madvise, mmap, mmap_anonymous, munmap, MapFlags, MmapAdvise, ProtFlags};
use nix::unistd::ftruncate;

use crate::cell::TerminalCell;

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
    pub fn new(capacity_lines: usize, cols: usize) -> io::Result<Self> {
        let page_size = 4096;
        let raw_line_bytes = cols * std::mem::size_of::<TerminalCell>();
        let line_bytes = (raw_line_bytes + 63) & !63;
        let raw_total = capacity_lines * line_bytes;
        let total_bytes = (raw_total + page_size - 1) & !(page_size - 1);

        let name = CStr::from_bytes_with_nul(b"smux_history\0").unwrap();
        let mfd = memfd_create(name, MFdFlags::MFD_CLOEXEC)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;

        ftruncate(&mfd, total_bytes as i64)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;

        let reserve_len = NonZeroUsize::new(total_bytes * 2)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "zero size"))?;

        let reserve_ptr = unsafe {
            mmap_anonymous(
                None,
                reserve_len,
                ProtFlags::PROT_NONE,
                MapFlags::MAP_PRIVATE | MapFlags::MAP_ANONYMOUS,
            )
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?
        };

        let chunk_len = NonZeroUsize::new(total_bytes).unwrap();

        let _m1 = unsafe {
            mmap(
                NonZeroUsize::new(reserve_ptr.as_ptr() as usize),
                chunk_len,
                ProtFlags::PROT_READ | ProtFlags::PROT_WRITE,
                MapFlags::MAP_SHARED | MapFlags::MAP_FIXED,
                &mfd,
                0,
            )
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?
        };

        let second_addr = reserve_ptr.as_ptr() as usize + total_bytes;
        let _m2 = unsafe {
            mmap(
                NonZeroUsize::new(second_addr),
                chunk_len,
                ProtFlags::PROT_READ | ProtFlags::PROT_WRITE,
                MapFlags::MAP_SHARED | MapFlags::MAP_FIXED,
                &mfd,
                0,
            )
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?
        };

        Ok(Self {
            ptr: reserve_ptr.cast(),
            capacity_lines,
            cols,
            line_bytes,
            total_bytes,
            head: 0,
        })
    }

    #[inline(always)]
    pub fn clear(&mut self) {
        self.head = 0;
    }

    #[inline(always)]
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

    #[inline(always)]
    pub fn get_line(&self, line_idx: usize) -> &[TerminalCell] {
        let norm_idx = line_idx % self.capacity_lines;
        let offset = norm_idx * (self.line_bytes / std::mem::size_of::<TerminalCell>());
        unsafe {
            let src = self.ptr.as_ptr().add(offset);
            std::slice::from_raw_parts(src, self.cols)
        }
    }

    #[inline(always)]
    pub fn get_line_mut(&mut self, line_idx: usize) -> &mut [TerminalCell] {
        let norm_idx = line_idx % self.capacity_lines;
        let offset = norm_idx * (self.line_bytes / std::mem::size_of::<TerminalCell>());
        unsafe {
            let src = self.ptr.as_ptr().add(offset);
            std::slice::from_raw_parts_mut(src, self.cols)
        }
    }

    pub fn reclaim_inactive_memory(&self, inactive_lines: usize) -> io::Result<()> {
        let pages_to_reclaim = (inactive_lines * self.line_bytes) / 4096;
        if pages_to_reclaim == 0 {
            return Ok(());
        }
        let bytes = pages_to_reclaim * 4096;
        unsafe {
            madvise(self.ptr.cast(), bytes, MmapAdvise::MADV_DONTNEED)
                .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        }
        Ok(())
    }

    pub fn head(&self) -> usize {
        self.head
    }

    pub fn capacity_lines(&self) -> usize {
        self.capacity_lines
    }

    pub fn cols(&self) -> usize {
        self.cols
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe {
            let _ = munmap(self.ptr.cast(), self.total_bytes * 2);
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

        for i in 0..150 {
            let mut line = vec![TerminalCell::default(); cols];
            line[0].codepoint = i as u32;
            buffer.append_line(&line);
        }

        assert_eq!(buffer.head(), 150);
        let line = buffer.get_line(149);
        assert_eq!(line[0].codepoint, 149);

        // Line 50 in ring corresponds to index 150 - 100 = 50
        let line_old = buffer.get_line(50);
        assert_eq!(line_old[0].codepoint, 50);

        // Verify madvise
        assert!(buffer.reclaim_inactive_memory(20).is_ok());
    }
}
