/// 256-bit hardware-accelerated `DamageTracker`.
/// Tracks damaged terminal rows using four 64-bit bitmasks with single-cycle `ctz` iteration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DamageTracker {
    pub mask: [u64; 4],
}

impl DamageTracker {
    #[must_use]
    pub const fn new() -> Self {
        Self { mask: [0; 4] }
    }

    #[inline]
    pub fn mark_row(&mut self, row: usize) {
        if row < 256 {
            let idx = row / 64;
            let bit = 1u64 << (row % 64);
            self.mask[idx] |= bit;
        }
    }

    #[inline]
    pub fn mark_range(&mut self, rows: std::ops::RangeInclusive<usize>) {
        let start = *rows.start();
        let end = (*rows.end()).min(255);
        if start > end {
            return;
        }
        let first_word = start / 64;
        let last_word = end / 64;
        let start_mask = !0u64 << (start % 64);
        let end_mask = !0u64 >> (63 - (end % 64));
        if first_word == last_word {
            self.mask[first_word] |= start_mask & end_mask;
        } else {
            self.mask[first_word] |= start_mask;
            self.mask[(first_word + 1)..last_word].fill(!0u64);
            self.mask[last_word] |= end_mask;
        }
    }

    #[inline]
    pub fn mark_all(&mut self, rows: usize) {
        if rows > 0 {
            self.mark_range(0..=rows - 1);
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.mask = [0; 4];
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        (self.mask[0] | self.mask[1] | self.mask[2] | self.mask[3]) == 0
    }

    /// Rows marked dirty, in ascending order.
    #[must_use]
    pub fn iter(&self) -> DamageRowIter {
        DamageRowIter {
            mask: self.mask,
            chunk_idx: 0,
        }
    }
}

/// A damaged row is a `usize` index; iterating a `&DamageTracker` is the same
/// traversal `iter` performs (and the reason `iter` has that name).
impl IntoIterator for &DamageTracker {
    type Item = usize;
    type IntoIter = DamageRowIter;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

pub struct DamageRowIter {
    mask: [u64; 4],
    chunk_idx: usize,
}

impl Iterator for DamageRowIter {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        while self.chunk_idx < 4 {
            let val = self.mask[self.chunk_idx];
            if val != 0 {
                let tz = val.trailing_zeros() as usize;
                let row = self.chunk_idx * 64 + tz;
                // Clear the lowest set bit in single cycle: val & (val - 1)
                self.mask[self.chunk_idx] &= val - 1;
                return Some(row);
            }
            self.chunk_idx += 1;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_damage_tracker_ctz() {
        let mut tracker = DamageTracker::new();
        assert!(tracker.is_empty());

        tracker.mark_row(0);
        tracker.mark_row(63);
        tracker.mark_row(64);
        tracker.mark_row(127);
        tracker.mark_row(255);

        assert!(!tracker.is_empty());
        let rows: Vec<usize> = tracker.iter().collect();
        assert_eq!(rows, vec![0, 63, 64, 127, 255]);

        tracker.clear();
        assert!(tracker.is_empty());
    }
}
