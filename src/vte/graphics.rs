//! Per-pane Kitty/iTerm2 graphics lifecycle — the docs/63 `SixelState` pattern
//! applied to the APC `G` protocol (docs/65: one owner file per feature).
//!
//! The grid never models image cells: placements are forwarded to the host,
//! which paints pixels over cells our diff believes are blanks. This struct is
//! the single owner of "what pixels may this pane still cause", as a bounded
//! ledger of `id -> (z, rect)`:
//!
//! ```text
//!                          upsert(id, rect, z)   [a=p place, a=f frame]
//!    Absent ──────────────────────────────────► Live { slots: [Slot; N] }
//!      ▲                                            │
//!      │ note_screen_clear: drop all, raise          ├─ remove(id)  [a=d delete]
//!      │ compositor full-invalidation latch          ├─ remove_all  [a=c / ambiguous]
//!      │ (pixels die with the grid anyway)           ├─ disarm      [scroll: rects stale]
//!      └─────────────────────────────────────────────┘
//! ```
//!
//! Forcing mirrors sixel: span writes intersecting a live rect mark the row;
//! render re-emits those rows' covered columns so cell-attached hosts delete
//! pixels the app meant to erase. Everything ambiguous resolves toward
//! over-counting (redundant re-emission is invisible; a missed erase is the
//! stale-artifact bug). `z` is recorded for future overlay-aware erasure;
//! today the union semantics make exact z unnecessary for forcing safety.

use crate::bsp::{CellPx, GridPos, GridSize, Rect};
use crate::geom::{PxExtent, cells, nonneg_u32, nonneg_u8, param_count};
use crate::damage::DamageTracker;

/// Max simultaneously-tracked image placements per pane. Kitty clients
/// animate hundreds of frames but only a handful of live ids at a time;
/// overflow evicts the least-recently-updated slot (its pixels then behave
/// like pre-fix: stale until the next full invalidation).
pub const MAX_IMAGES: usize = 16;

#[derive(Clone, Copy, Default)]
struct Slot {
    /// 0 = never used. Image ids are client-chosen positive ints per spec.
    id: u32,
    z: i16,
    rect: Rect,
    /// Upsert stamp for FIFO eviction (u64 to avoid wrap logic).
    seq: u64,
}

const EMPTY_SLOT: Slot = Slot {
    id: 0,
    z: 0,
    rect: Rect {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
    },
    seq: 0,
};

/// Pane-local graphics ledger (latch, never a queue: floods stay O(1)).
#[derive(Default)]
pub struct GraphicsState {
    slots: [Slot; MAX_IMAGES],
    count: u8,
    seq: u64,
    /// A screen-clear happened while pixels were live (compositor latch).
    cleared_latch: bool,
    /// Rows whose cell writes overlapped any live rect (driven by render).
    touched_rows: DamageTracker,
    /// Next pseudo-id for placements without `i=` (anonymous images).
    next_anon: u32,
}

impl GraphicsState {
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Copy of live rects for the render force-pass (stack-bound, zero alloc).
    #[must_use]
    pub fn snapshot_rects(&self) -> RectList {
        let mut list = RectList::default();
        for s in &self.slots {
            if s.id != 0 && s.rect.width > 0 && s.rect.height > 0 {
                list.push(s.rect);
            }
        }
        list
    }

    /// Place/compose (`a=p`/`a=f`) — parse the KV header (never the payload:
    /// O(header), not O(image)) and update the ledger. Rect `None` (size
    /// undecodable) records the image as live-without-rect: it raises the
    /// clear latch but cannot be forced; same trust order as docs/63.
    pub fn note_place(&mut self, header: &[u8], pos: GridPos, screen: GridSize, cell: CellPx) {
        let kv = KvHeader::parse(header);
        let id = match kv.id {
            Some(i) if i != 0 => i,
            _ => {
                self.next_anon = self.next_anon.wrapping_add(1).max(1);
                self.next_anon
            }
        };
        let rect = kv.cover_rect(pos, screen, cell);
        self.upsert(id, rect, kv.z);
    }

    fn upsert(&mut self, id: u32, rect: Option<Rect>, z: i16) {
        self.seq += 1;
        if let Some(s) = self.slots.iter_mut().find(|s| s.id == id) {
            s.rect = rect.unwrap_or(s.rect); // keep last known envelope
            s.z = z;
            s.seq = self.seq;
            return;
        }
        let slot = match self.slots.iter_mut().find(|s| s.id == 0) {
            Some(s) => s,
            None => self.slots.iter_mut().min_by_key(|s| s.seq).unwrap(), // evict oldest
        };
        *slot = Slot {
            id,
            z,
            rect: rect.unwrap_or(EMPTY_SLOT.rect),
            seq: self.seq,
        };
        // count = live ids; "live without rect" still gates is_empty() so the
        // clear-latch safety applies, while forcing simply never sees a hit.
        self.count = param_count(self.slots.iter().filter(|s| s.id != 0).count());
    }

    /// Delete (`a=d`): `id = Some(i)` removes that placement; `None` removes
    /// all (spec says "at cursor"; over-deleting only costs redundant forces).
    pub fn note_delete(&mut self, id: Option<u32>) {
        match id {
            Some(i) if i != 0 => self.remove_id(i),
            _ => self.note_delete_all(),
        }
    }

    /// Delete all (`a=c` or ambiguous `a=d`). Client-explicit erasure: the
    /// forwarded APC already tells the host to delete, so the ledger simply
    /// drops — NO full-invalidation latch (that would repaint for nothing).
    /// The latch stays reserved for silent-loss paths (`note_screen_clear`).
    pub fn note_delete_all(&mut self) {
        self.remove_all();
    }

    fn remove_id(&mut self, id: u32) {
        if let Some(s) = self.slots.iter_mut().find(|s| s.id == id) {
            *s = EMPTY_SLOT;
            self.recount();
        }
    }

    fn remove_all(&mut self) {
        self.slots = [EMPTY_SLOT; MAX_IMAGES];
        self.count = 0;
        self.touched_rows.clear();
    }

    fn recount(&mut self) {
        self.count = param_count(self.slots.iter().filter(|s| s.id != 0).count());
        // Rows may still be touched by the surviving rects; keep tracker,
        // render re-checks against the (smaller) snapshot — over-force only.
    }

    /// The pane's screen was cleared while graphics were live.
    #[inline]
    pub fn note_screen_clear(&mut self) {
        if self.count > 0 {
            self.remove_all();
            self.cleared_latch = true;
        }
    }

    /// Pane-tree lifecycle (docs/65 §6). Detach/resize make every pane-local
    /// rect stale while the host still holds the pixels, so the ledger drops
    /// and raises the compositor full-invalidation latch (`note_screen_clear`);
    /// this is the silent-loss path, unlike client-explicit deletes. Focus is
    /// pixel-irrelevant.
    #[inline]
    pub fn note_tree_event(&mut self, ev: crate::tree_event::TreeEvent) {
        use crate::tree_event::TreeEvent;
        match ev {
            TreeEvent::Detached { .. } | TreeEvent::Resized { .. } => self.note_screen_clear(),
            TreeEvent::Focused { .. } => {}
        }
    }

    /// Scroll-region content shift: pane-local rects go stale; the scroll's
    /// wholesale row damage repaints over host pixels.
    #[inline]
    pub fn disarm(&mut self) {
        self.slots = [EMPTY_SLOT; MAX_IMAGES];
        self.count = 0;
        self.touched_rows.clear();
        // No latch: unlike a clear, scrolled-away images are the host's
        // problem exactly like sixel's stale-scroll limitation (docs/63 §4).
    }

    #[inline]
    pub fn take_cleared(&mut self) -> bool {
        std::mem::take(&mut self.cleared_latch)
    }

    #[inline]
    pub fn take_touched_rows(&mut self) -> DamageTracker {
        std::mem::take(&mut self.touched_rows)
    }

    /// Record a cell span write `[start_col, end_col)` on `row` when it
    /// overlaps any live rect (columns over-count across ids — safe).
    pub fn note_span_write(&mut self, row: usize, start_col: usize, end_col: usize) {
        if self.count == 0 {
            return;
        }
        for s in &self.slots {
            if s.id == 0 {
                continue;
            }
            let ov = s.rect;
            if row >= ov.y as usize
                && (cells(row)) < ov.bottom()
                && start_col < ov.right() as usize
                && end_col > ov.x as usize
            {
                self.touched_rows.mark_row(row);
                return;
            }
        }
    }
}

/// Inline copy buffer for the render pass (avoids borrowing the ledger while
/// the compositor mutates).
#[derive(Default, Clone, Copy)]
pub struct RectList {
    items: [Rect; MAX_IMAGES],
    len: u8,
}

impl RectList {
    fn push(&mut self, r: Rect) {
        if (self.len as usize) < MAX_IMAGES {
            self.items[self.len as usize] = r;
            self.len += 1;
        }
    }
    /// The live rects, in insertion order.
    #[inline]
    pub fn iter(&self) -> std::slice::Iter<'_, Rect> {
        self.items[..self.len as usize].iter()
    }
}

impl<'a> IntoIterator for &'a RectList {
    type Item = &'a Rect;
    type IntoIter = std::slice::Iter<'a, Rect>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Parsed subset of a Kitty Graphics KV header (`a=p,i=3,x=0,y=12,w=80,h=48,z=1,q=2`).
pub struct KvHeader {
    pub action: Option<u8>,
    pub id: Option<u32>,
    pub quiet: u8,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    /// Declared column/row counts (`c=`/`r=`), authoritative when present.
    pub cols: Option<u32>,
    pub rows: Option<u32>,
    pub z: i16,
}

impl KvHeader {
    /// O(header) scan — stops at the `;` that begins payload data.
    #[must_use]
    pub fn parse(header: &[u8]) -> Self {
        let mut kv = Self {
            action: None,
            id: None,
            quiet: 0,
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            cols: None,
            rows: None,
            z: 0,
        };
        let header = match header.iter().position(|&b| b == b';') {
            Some(i) => &header[..i],
            None => header,
        };
        let Ok(s) = std::str::from_utf8(header) else {
            return kv;
        };
        for piece in s.split(',') {
            let Some((k, v)) = piece.split_once('=') else {
                continue;
            };
            let n = v.parse::<i64>().ok();
            match k {
                "a" => kv.action = v.as_bytes().first().copied(),
                "i" => kv.id = n.map(|n| nonneg_u32(n.max(0))),
                "q" => kv.quiet = n.map_or(0, |n| nonneg_u8(n.clamp(0, 2))),
                "x" => kv.x = n.map_or(0, |n| nonneg_u32(n.max(0))),
                "y" => kv.y = n.map_or(0, |n| nonneg_u32(n.max(0))),
                "w" => kv.w = n.map_or(0, |n| nonneg_u32(n.max(0))),
                "h" => kv.h = n.map_or(0, |n| nonneg_u32(n.max(0))),
                "c" => kv.cols = n.map(|n| nonneg_u32(n.max(0))),
                "r" => kv.rows = n.map(|n| nonneg_u32(n.max(0))),
                "z" => {
                    kv.z = n
                        .map_or(0, |n| i16::try_from(n).unwrap_or(0));
                }
                _ => {}
            }
        }
        kv
    }

    /// Envelope in cells: `c=`/`r=` are exact (converted at the cell size);
    /// otherwise pixel fields fold the cursor offsets in. The ceil/clamp bias
    /// itself lives in `CellPx::cover_rect` (docs/63), now the ONLY
    /// px->cells crossing in the codebase (docs/65: unit-typed primitives).
    #[must_use]
    pub fn cover_rect(&self, pos: GridPos, screen: GridSize, cell: CellPx) -> Option<Rect> {
        let cw = u32::from(cell.width.max(1));
        let ch = u32::from(cell.height.max(1));
        let extent = PxExtent::new(
            self.cols
                .map_or(self.w + self.x, |c| c.saturating_mul(cw)),
            self.rows
                .map_or(self.h + self.y, |r| r.saturating_mul(ch)),
        );
        cell.cover_rect(pos, extent, screen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bsp::{CellPx, GridSize};

    fn cell() -> CellPx {
        CellPx {
            width: 8,
            height: 16,
        }
    }
    fn screen() -> GridSize {
        GridSize {
            width: 80,
            height: 24,
        }
    }

    #[test]
    fn kv_header_parse_and_envelope() {
        // c=/r= cell counts win over pixel math.
        let kv = KvHeader::parse(b"a=p,i=3,c=10,r=2,w=800,h=48");
        assert_eq!(kv.action, Some(b'p'));
        assert_eq!(kv.id, Some(3));
        let rect = kv.cover_rect(GridPos::new(5, 4), screen(), cell()).unwrap();
        assert_eq!(rect, Rect::new(5, 4, 10, 2));

        // Pixel math: 80x48 px at 8x16 = 10x3 cells, offsets folded in.
        let kv = KvHeader::parse(b"a=p,w=80,h=48");
        let rect = kv.cover_rect(GridPos::new(0, 0), screen(), cell()).unwrap();
        assert_eq!(rect, Rect::new(0, 0, 10, 3));
        let kv = KvHeader::parse(b"a=p,x=4,w=80,h=48,z=2");
        let rect = kv.cover_rect(GridPos::new(0, 0), screen(), cell()).unwrap();
        assert_eq!(rect.width, 11); // ceil((80+4)/8) — over-count to the right
        assert_eq!(rect.x, 0); // never shifted right

        // Unknown size -> no rect (still latches on clear).
        let kv = KvHeader::parse(b"a=p,i=7");
        assert!(kv.cover_rect(GridPos::ZERO, screen(), cell()).is_none());

        // Payload data after ';' is never scanned.
        let kv = KvHeader::parse(b"a=d,i=3;Z[v#0;64;1q");
        assert_eq!(kv.action, Some(b'd'));
        assert_eq!(kv.id, Some(3));

        // Malformed header degrades to empty, not panic.
        let kv = KvHeader::parse(b"a=?,,,!!!garbage");
        assert_eq!(kv.id, None);
    }

    #[test]
    fn ledger_lifecycle() {
        let mut g = GraphicsState::default();
        assert!(g.is_empty());

        g.note_place(b"a=p,i=1,c=4,r=1", GridPos::new(0, 2), screen(), cell());
        g.note_place(b"a=p,i=2,c=4,r=1", GridPos::new(10, 2), screen(), cell());
        assert_eq!(g.count, 2);

        // Frame update (a=f) replaces the same id, not a new slot.
        g.note_place(b"a=f,i=1,w=80,h=16", GridPos::new(0, 2), screen(), cell());
        assert_eq!(g.count, 2);

        // Span writes gate by overlap with any live rect.
        g.note_span_write(2, 0, 3); // inside i=1
        g.note_span_write(2, 10, 13); // inside i=2
        g.note_span_write(5, 0, 79); // outside all rects' rows
        let touched = g.take_touched_rows();
        assert!(touched.iter().collect::<Vec<_>>().contains(&2));
        assert!(!touched.iter().collect::<Vec<_>>().contains(&5));

        // Targeted delete.
        g.note_delete(Some(2));
        assert_eq!(g.count, 1);
        // Ambiguous delete (no id) clears the ledger; the forwarded APC tells
        // the host to erase, so no full-invalidation latch is raised.
        g.note_delete(None);
        assert!(g.is_empty());
        assert!(!g.take_cleared());
    }

    #[test]
    fn eviction_and_clear() {
        let mut g = GraphicsState::default();
        let max_images = u32::try_from(MAX_IMAGES).unwrap();
        for i in 1..=(max_images + 4) {
            g.note_place(
                format!("a=p,i={i},c=1,r=1").as_bytes(),
                GridPos::new(0, 0),
                screen(),
                cell(),
            );
        }
        assert_eq!(g.count as usize, MAX_IMAGES);
        // Oldest evicted: id 1 gone, newest present.
        let rects = g.snapshot_rects();
        assert!(g.slots.iter().any(|s| s.id == (max_images + 4)));
        assert!(!g.slots.iter().any(|s| s.id == 1));
        assert_eq!(rects.iter().count(), MAX_IMAGES);

        g.note_screen_clear();
        assert!(g.is_empty());
        assert!(g.take_cleared());
        g.disarm();
        assert!(g.is_empty());
        assert!(!g.take_cleared());
    }

    #[test]
    fn anonymous_placements_get_distinct_ids() {
        let mut g = GraphicsState::default();
        g.note_place(b"a=p,c=1,r=1", GridPos::new(0, 0), screen(), cell());
        g.note_place(b"a=p,c=1,r=1", GridPos::new(1, 0), screen(), cell());
        assert_eq!(g.count, 2);
    }
}
