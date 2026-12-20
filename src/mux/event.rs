//! Structural pane-tree lifecycle events (docs/65 §6).
//!
//! Tree mechanics (close, stash, focus, resize) are owned by `session.rs`, but
//! the state that depends on them is owned elsewhere: a pane's pixel sources
//! (`vte/sixel.rs`, `vte/graphics.rs`) and Session's host mirrors
//! (`host_osc9`, `host_pointer`). Before this type, every mutation site had to
//! *remember* to invalidate; forgetting one left stale pixels on the host.
//!
//! `TreeEvent` turns that memory into an exhaustive match: adding a pixel
//! source or a tree mutation forces every lifecycle arm to be written down.
//! It is deliberately `Copy` with no payload beyond the pane id, and events
//! are emitted only on structural changes — never per frame, so the hot paths
//! pay nothing.

/// One structural change to the pane tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeEvent {
    /// The pane is leaving the visible tree (close or stash). Its state is
    /// dropped with it, but the host may still show pixels it painted.
    Detached { pane_id: u32 },
    /// The active pane changed. Metadata mirrors are render-diffed off the
    /// active pane, so pixel state treats this as a no-op; the arm exists so
    /// a future focus-scoped feature has to declare its policy.
    Focused { pane_id: u32, active: bool },
    /// The pane's cell geometry changed (split, drag, resize, zoom, or a
    /// screen resize). Pane-local rects no longer map to host cells.
    Resized { pane_id: u32 },
}
