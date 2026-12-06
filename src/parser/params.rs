//! Stack-backed CSI parameter representation with first-class ITU-T T.416 colon sub-parameter support.

pub const MAX_PARAMS: usize = 32;

/// Fixed-size parameter storage for ANSI / DEC Control Sequence Introducer (CSI) sequences.
///
/// Eliminates all heap allocations and dynamic vectors. Supports both semicolon-separated
/// parameters (`CSI 38;2;255;0;0 m`) and ITU-T T.416 colon-separated sub-parameters
/// (`CSI 38:2::255:0:0 m`), tracking sub-parameter boundaries via an internal 32-bit bitmask.
#[derive(Clone, Copy, Debug)]
pub struct CsiParams {
    pub values: [u16; MAX_PARAMS],
    pub has_val: [bool; MAX_PARAMS],
    /// Bitmask: bit `i` is set if `values[i]` was preceded by a colon (`:`) rather than a semicolon.
    pub sub_mask: u32,
    pub count: u8,
    /// The CSI introducer prefix, if any: `?` (DEC private), `>` (secondary
    /// DA / Kitty push), `<` (SGR mouse / Kitty pop), `=` (Kitty set), `!`
    /// (DECSTR). One field because a sequence has at most ONE prefix — the
    /// five booleans this replaces could all be set at once, which is not a
    /// state any parser can produce and every consumer had to re-check.
    pub prefix: Option<u8>,
}

impl CsiParams {
    /// The parameter values actually parsed, in stream order. Iterating this
    /// (instead of `0..len()` indexing `values`) is what keeps a future
    /// storage change from silently changing loop bounds.
    #[inline]
    #[must_use]
    pub fn used(&self) -> &[u16] {
        &self.values[..self.len().min(MAX_PARAMS)]
    }

    /// True when the sequence carried `byte` as its introducer prefix.
    #[inline]
    #[must_use]
    pub const fn has_prefix(&self, byte: u8) -> bool {
        matches!(self.prefix, Some(p) if p == byte)
    }
}

impl Default for CsiParams {
    fn default() -> Self {
        Self::new()
    }
}

impl CsiParams {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            values: [0; MAX_PARAMS],
            has_val: [false; MAX_PARAMS],
            sub_mask: 0,
            count: 0,
            prefix: None,
        }
    }

    #[inline]
    pub fn reset(&mut self) {
        self.values = [0; MAX_PARAMS];
        self.has_val = [false; MAX_PARAMS];
        self.sub_mask = 0;
        self.count = 0;
        self.prefix = None;
    }

    #[inline]
    pub fn push_digit(&mut self, digit: u8) {
        let idx = self.count as usize;
        if idx < MAX_PARAMS {
            self.values[idx] = self.values[idx]
                .saturating_mul(10)
                .saturating_add(u16::from(digit));
            self.has_val[idx] = true;
        }
    }

    #[inline]
    pub fn next_param(&mut self) {
        if (self.count as usize) < MAX_PARAMS {
            self.count += 1;
        }
    }

    #[inline]
    pub fn next_subparam(&mut self) {
        if (self.count as usize) < MAX_PARAMS {
            self.count += 1;
            if (self.count as usize) < MAX_PARAMS {
                self.sub_mask |= 1 << self.count;
            }
        }
    }

    #[inline]
    pub fn finalize(&mut self) {
        if self.count == 0 {
            if self.has_val[0] {
                self.count = 1;
            }
        } else if (self.count as usize) < MAX_PARAMS && self.has_val[self.count as usize] {
            self.count += 1;
        }
    }

    #[inline]
    #[must_use]
    pub fn get(&self, idx: usize, default: u16) -> u16 {
        if idx < self.count as usize && self.has_val[idx] && self.values[idx] != 0 {
            self.values[idx]
        } else {
            default
        }
    }

    #[inline]
    #[must_use]
    pub fn get_raw(&self, idx: usize) -> Option<u16> {
        if idx < self.count as usize && self.has_val[idx] {
            Some(self.values[idx])
        } else {
            None
        }
    }

    #[inline]
    #[must_use]
    pub fn is_subparam(&self, idx: usize) -> bool {
        (self.sub_mask & (1 << idx)) != 0
    }

    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.count as usize
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_csi_params_semicolon() {
        let mut p = CsiParams::new();
        // Simulate "12;34;56"
        p.push_digit(1);
        p.push_digit(2);
        p.next_param();
        p.push_digit(3);
        p.push_digit(4);
        p.next_param();
        p.push_digit(5);
        p.push_digit(6);
        p.finalize();

        assert_eq!(p.len(), 3);
        assert_eq!(p.get(0, 0), 12);
        assert_eq!(p.get(1, 0), 34);
        assert_eq!(p.get(2, 0), 56);
        assert!(!p.is_subparam(0));
        assert!(!p.is_subparam(1));
        assert!(!p.is_subparam(2));
    }

    #[test]
    fn test_csi_params_colon_subparams() {
        let mut p = CsiParams::new();
        // Simulate "38:2::255:128:64"
        p.push_digit(3);
        p.push_digit(8);
        p.next_subparam();
        p.push_digit(2);
        p.next_subparam();
        // empty color space ID
        p.next_subparam();
        p.push_digit(2);
        p.push_digit(5);
        p.push_digit(5);
        p.next_subparam();
        p.push_digit(1);
        p.push_digit(2);
        p.push_digit(8);
        p.next_subparam();
        p.push_digit(6);
        p.push_digit(4);
        p.finalize();

        assert_eq!(p.len(), 6);
        assert_eq!(p.get(0, 0), 38);
        assert_eq!(p.get(1, 0), 2);
        assert!(!p.has_val[2]); // empty color space
        assert_eq!(p.get(3, 0), 255);
        assert_eq!(p.get(4, 0), 128);
        assert_eq!(p.get(5, 0), 64);

        assert!(!p.is_subparam(0));
        assert!(p.is_subparam(1));
        assert!(p.is_subparam(2));
        assert!(p.is_subparam(3));
        assert!(p.is_subparam(4));
        assert!(p.is_subparam(5));
    }
}
