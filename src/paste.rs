//! Bracketed-paste framing lifecycle (docs/65: one owner per feature).
//!
//! DATA MODEL (linear + annotated): the framer emits ONE `bytes` buffer in
//! stream order — keystrokes and paste payloads inline, markers stripped —
//! plus `spans`: `(start, end)` index metadata marking where each paste
//! unit actually lives inside the buffer. The buffer is the truth; the
//! ranges are pure annotation. No `Vec<Vec<u8>>` unit staging, no
//! rest/payload split that loses relative order, no delivery callback
//! crossing `&mut self` fields.
//!
//! STATE: whether a paste is mid-flight (content accumulating in a pending
//! buffer until the end marker is CONFIRMED — an unterminated paste is
//! never annotated), the end-marker scan watermark, and the carry buffer
//! for a start marker torn across reads.
//!
//! Invariants preserved verbatim from the old inline implementation
//! (docs/25/29 lineage):
//! - a bare ESC (1-byte marker prefix) is never carried: keypress latency
//!   beats theoretical paste sources (foot writes markers atomically);
//! - the end-marker scan resumes from a watermark minus (marker-1) bytes so
//!   a split `\x1b[201~` is found;
//! - content is defensively stripped of complete end markers (raw paste
//!   sources) — unreachable through foot, kept as a guard.

/// CSI 200 ~ — start of a bracketed paste.
pub const PASTE_START: &[u8; 6] = b"\x1b[200~";
/// CSI 201 ~ — end of a bracketed paste.
pub const PASTE_END: &[u8; 6] = b"\x1b[201~";

/// A paste unit's location inside [`Framed::bytes`] (half-open, u32 is
/// plenty: one stdin read is bounded by the 1 KiB chunk + carry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasteSpan {
    pub start: u32,
    pub end: u32,
}

impl PasteSpan {
    #[inline(always)]
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    #[inline(always)]
    pub const fn len(&self) -> u32 {
        self.end - self.start
    }
}

/// One chunk's worth of framed output: linear stream bytes + span
/// annotations for the paste units within them.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Framed {
    pub bytes: Vec<u8>,
    /// In stream order; non-overlapping, ascending. Empty when the chunk
    /// carried no COMPLETED paste (in-flight content lives in the framer).
    pub spans: Vec<PasteSpan>,
}

impl Framed {
    /// View of a span's payload.
    #[inline(always)]
    pub fn paste(&self, span: PasteSpan) -> &[u8] {
        &self.bytes[span.start as usize..span.end as usize]
    }

    /// Iterate completed payloads with their spans.
    pub fn units(&self) -> impl Iterator<Item = (PasteSpan, &[u8])> {
        self.spans
            .iter()
            .map(move |&sp| (sp, &self.bytes[sp.start as usize..sp.end as usize]))
    }
}

#[derive(Default)]
pub struct PasteFramer {
    in_paste: bool,
    /// Pending (not yet CONFIRMED) paste content; appended to `bytes` as an
    /// annotated span only when the end marker arrives.
    pending: Vec<u8>,
    /// Watermark into `pending`: first offset that may contain a (split) end marker.
    scan_from: usize,
    /// 0 or 2..=5 trailing bytes that are a strict prefix of PASTE_START.
    carry: Vec<u8>,
}

impl PasteFramer {
    #[inline(always)]
    pub fn in_paste(&self) -> bool {
        self.in_paste
    }

    /// Test-visible carry state (split-marker diagnostics).
    #[inline(always)]
    pub fn carry(&self) -> &[u8] {
        &self.carry
    }

    /// First index of `needle` in `hay[offset..]`.
    fn find_subslice_from(hay: &[u8], offset: usize, needle: &[u8]) -> Option<usize> {
        if hay.len() < needle.len() {
            return None;
        }
        let mut i = offset.min(hay.len().saturating_sub(needle.len()));
        while i + needle.len() <= hay.len() {
            if hay[i] == needle[0] && &hay[i..i + needle.len()] == needle {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    /// Length (0, or 2..=5) of a trailing slice of `bytes` that is a strict
    /// prefix of the start marker. A 1-byte match (bare ESC) is deliberately
    /// excluded: Esc keypresses must be forwarded instantly (keyboard
    /// latency), and foot emits the 6-byte marker in a single atomic write,
    /// so a 1-byte split is not a realistic paste source.
    fn partial_marker_suffix(rest: &[u8]) -> usize {
        for keep in (2..PASTE_START.len()).rev() {
            if rest.len() >= keep && PASTE_START.starts_with(&rest[rest.len() - keep..]) {
                return keep;
            }
        }
        0
    }

    /// Append `content` to `dest` with any complete end markers removed
    /// (defensive; see module docs). Returns the appended length.
    fn strip_paste_end_into(content: &[u8], dest: &mut Vec<u8>) {
        let mut i = 0;
        while i < content.len() {
            if content[i] == PASTE_END[0]
                && i + PASTE_END.len() <= content.len()
                && &content[i..i + PASTE_END.len()] == PASTE_END
            {
                i += PASTE_END.len();
            } else {
                dest.push(content[i]);
                i += 1;
            }
        }
    }

    /// Consume bracketed-paste framing from one host-stdin chunk.
    ///
    /// Returns `None` when the chunk is paste-irrelevant (keystroke fast
    /// path: no ESC, no in-flight paste, no carry) — the caller forwards
    /// the ORIGINAL slice with zero copying.
    pub fn ingest(&mut self, chunk: &[u8]) -> Option<Framed> {
        if !self.in_paste && self.carry.is_empty() && !chunk.contains(&0x1b) {
            return None;
        }
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(chunk);
        let mut framed = Framed::default();
        loop {
            if self.in_paste {
                self.pending.extend_from_slice(&buf); // keep ALL bytes: no per-read loss
                match Self::find_subslice_from(&self.pending, self.scan_from, PASTE_END) {
                    Some(i) => {
                        // CONFIRMED: content joins the linear buffer as one
                        // annotated span; everything after the marker keeps
                        // scanning in stream order.
                        let start = framed.bytes.len() as u32;
                        Self::strip_paste_end_into(&self.pending[..i], &mut framed.bytes);
                        framed
                            .spans
                            .push(PasteSpan::new(start, framed.bytes.len() as u32));
                        buf = self.pending.split_off(i + PASTE_END.len());
                        self.pending.clear();
                        self.in_paste = false;
                        self.scan_from = 0;
                    }
                    None => {
                        // The end marker may be split across reads: rescan the
                        // last 5 bytes (max marker prefix) on the next chunk.
                        self.scan_from = self
                            .pending
                            .len()
                            .saturating_sub(PASTE_END.len() - 1);
                        return Some(framed);
                    }
                }
            } else {
                match Self::find_subslice_from(&buf, 0, PASTE_START) {
                    Some(i) => {
                        framed.bytes.extend_from_slice(&buf[..i]); // keystrokes, in order
                        self.in_paste = true;
                        self.scan_from = 0;
                        buf.drain(..i + PASTE_START.len());
                    }
                    None => {
                        let keep = Self::partial_marker_suffix(&buf);
                        let split = buf.len() - keep;
                        framed.bytes.extend_from_slice(&buf[..split]);
                        buf.drain(..split);
                        self.carry = buf; // 2..=5 bytes, or empty
                        return Some(framed);
                    }
                }
            }
            if buf.is_empty() {
                return Some(framed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untouched_fast_path() {
        let mut f = PasteFramer::default();
        assert!(f.ingest(b"ls -la\n").is_none());
        let r = f.ingest(b"\x1b[A").unwrap(); // ESC forces classification
        assert_eq!(r.bytes, b"\x1b[A".to_vec());
        assert!(r.spans.is_empty());
        assert!(!f.in_paste());
        assert!(f.carry().is_empty());
    }

    #[test]
    fn linear_bytes_with_inline_span_and_surrounding_keys() {
        let mut f = PasteFramer::default();
        // "ab" + paste + "cd" arrives as ONE buffer in stream order now.
        let r = f.ingest(b"ab\x1b[200~XY\x1b[201~cd").unwrap();
        assert_eq!(r.bytes, b"abXYcd".to_vec());
        assert_eq!(r.spans, vec![PasteSpan::new(2, 4)]);
        assert_eq!(r.paste(r.spans[0]), b"XY");
        assert_eq!(r.units().collect::<Vec<_>>(), vec![(PasteSpan::new(2, 4), b"XY".as_slice())]);
        assert!(!f.in_paste());
    }

    #[test]
    fn split_start_marker_carries_2_to_5_bytes_only() {
        let mut f = PasteFramer::default();
        let r = f.ingest(b"x\x1b[20").unwrap();
        assert_eq!(r.bytes, b"x".to_vec());
        assert!(r.spans.is_empty());
        assert_eq!(f.carry(), b"\x1b[20");
        let r2 = f.ingest(b"0~body\x1b[201~").unwrap();
        assert_eq!(r2.bytes, b"body".to_vec());
        assert_eq!(r2.spans, vec![PasteSpan::new(0, 4)]);
        assert!(f.carry().is_empty());
        // Bare trailing ESC is NOT carried (latency rule).
        let r3 = f.ingest(b"z\x1b").unwrap();
        assert_eq!(r3.bytes, b"z\x1b".to_vec());
        assert!(f.carry().is_empty());
    }

    #[test]
    fn paste_spanning_reads_is_only_annotated_when_confirmed() {
        let mut f = PasteFramer::default();
        let p1 = f.ingest(b"\x1b[200~hello wor").unwrap();
        // Unconfirmed content stays in the framer, NOT in the buffer.
        assert!(p1.bytes.is_empty());
        assert!(p1.spans.is_empty());
        assert!(f.in_paste());
        let p2 = f.ingest(b"ld\x1b[20").unwrap();
        assert!(p2.spans.is_empty());
        let done = f.ingest(b"1~tail").unwrap();
        // Confirmed on the third read: payload + trailing keys, ordered.
        assert_eq!(done.bytes, b"hello worldtail".to_vec());
        assert_eq!(done.spans, vec![PasteSpan::new(0, 11)]);
        assert_eq!(done.paste(done.spans[0]), b"hello world");
        assert!(!f.in_paste());
    }

    #[test]
    fn two_pastes_in_one_chunk_ordered_spans() {
        let mut f = PasteFramer::default();
        let r = f.ingest(b"k1\x1b[200~A\x1b[201~m\x1b[200~BB\x1b[201~k2").unwrap();
        assert_eq!(r.bytes, b"k1AmBBk2".to_vec());
        assert_eq!(r.spans, vec![PasteSpan::new(2, 3), PasteSpan::new(4, 6)]);
        let units: Vec<_> = r.units().map(|(_, u)| u.to_vec()).collect();
        assert_eq!(units, vec![b"A".to_vec(), b"BB".to_vec()]);
    }

    #[test]
    fn stray_end_markers_after_confirmation_flow_to_keypath() {
        let mut f = PasteFramer::default();
        let r = f.ingest(b"\x1b[200~a\x1b[201~\x1b[201~b\x1b[201~").unwrap();
        // First END confirms "a". A second START never appears, so the
        // remaining raw END sequences are ordinary keypath bytes (identical
        // to the old inline behavior) — the span buffer only ever holds
        // CONFIRMED paste content.
        assert_eq!(r.bytes, b"a\x1b[201~b\x1b[201~".to_vec());
        assert_eq!(r.spans, vec![PasteSpan::new(0, 1)]);
        assert_eq!(r.paste(r.spans[0]), b"a");
    }
}
