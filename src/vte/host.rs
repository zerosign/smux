use std::path::PathBuf;

use crate::layout::bsp::GridPos;
use crate::mux::osc_7501::{ProgramStatus, parse_osc_7501};

use super::ReplySink;
use super::extras::CellExtras;
use super::cursor::CursorState;

/// Borrowed snapshot of sticky out-of-grid per-pane host mirrors (`OSC 9;4`, `OSC 22`, etc.).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostMirrors<'a> {
    pub osc9_progress: Option<(u8, u8)>,
    pub pointer_shape: Option<&'a str>,
}

/// Frame-transient host-terminal output event emitted during PTY parsing and drained on render.
#[derive(Debug, PartialEq, Eq)]
pub enum HostEvent {
    Notification { title: String, msg: String },
    ApcForward(Vec<u8>),
    ClipboardWrite { target: String, data: String },
    PointerShape(String),
    Sixel { pos: GridPos, data: Vec<u8> },
}

/// Outer/pane color scheme reported to DEC `?996n` / `?997n` queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum ColorScheme {
    #[default]
    Dark = 1,
    Light = 2,
}

impl ColorScheme {
    #[inline]
    #[must_use]
    pub const fn dsr_notification(self) -> &'static [u8] {
        match self {
            Self::Dark => b"\x1b[?997;1n",
            Self::Light => b"\x1b[?997;2n",
        }
    }
}

/// Host-terminal & UI metadata emitted/tracked per pane (OSC titles, CWD, progress, Sixel, APC).
#[derive(Default)]
pub struct HostBridge {
    title: String,
    cwd: Option<PathBuf>,
    semantic_prompts: Vec<(usize, u8, Option<i32>)>,
    osc9_progress: Option<(u8, u8)>,
    pointer_shape: Option<String>,
    pending_events: Vec<HostEvent>,
    color_scheme: ColorScheme,
    /// Pane-local Sixel lifecycle: emitted/clear latches and the host-covered
    /// cell rect, consolidated on one state machine (docs/63).
    sixel: crate::vte::sixel::SixelState,
    /// Pane-local Kitty/iTerm2 graphics ledger (docs/65): live placements as
    /// id -> (z, rect), forced-erase and clear-latch mirrors of sixel.
    graphics: crate::vte::graphics::GraphicsState,
    /// Level-latched BEL from this pane (docs/62). A latch, never a queue:
    /// bell floods stay O(1) and idempotent. Consumed by Session's attention
    /// drain via `take_bell_latch`.
    bell_latched: bool,
    /// Kitty desktop-notification two-stage accumulator (`OSC 99`), single slot
    /// like foot's `term->kitty_notification`; id changes replace it.
    kitty_note: Option<KittyNoteState>,
}

/// Shared lifecycle for pane-local forwarded host pixel owners (Sixel, Kitty).
pub(crate) trait PixelSource {
    fn clear(&mut self);
    fn disarm(&mut self);
    fn note_span_write(&mut self, row: usize, start_col: usize, end_col: usize);
    fn take_layer(&mut self) -> (OverlayLayer, bool);
}

#[cfg_attr(not(any(feature = "sixel", feature = "kitty-graphics")), allow(dead_code))]
#[inline]
#[must_use]
pub(crate) fn rect_overlaps_span(
    ov: crate::layout::bsp::Rect,
    row: usize,
    start_col: usize,
    end_col: usize,
) -> bool {
    row >= ov.y as usize
        && crate::layout::geom::cells(row) < ov.bottom()
        && start_col < ov.right() as usize
        && end_col > ov.x as usize
}

/// One pixel owner's live rects and overlapping cell-write rows for a frame.
#[derive(Default)]
pub struct OverlayLayer {
    rects: crate::vte::graphics::RectList,
    touched: crate::term::damage::DamageTracker,
}

impl OverlayLayer {
    #[cfg_attr(not(any(feature = "sixel", feature = "kitty-graphics")), allow(dead_code))]
    #[inline]
    #[must_use]
    pub(crate) const fn new(
        rects: crate::vte::graphics::RectList,
        touched: crate::term::damage::DamageTracker,
    ) -> Self {
        Self { rects, touched }
    }

    #[inline]
    #[must_use]
    pub fn rects(&self) -> &[crate::layout::bsp::Rect] {
        self.rects.as_slice()
    }

    #[inline]
    #[must_use]
    pub const fn touched(&self) -> &crate::term::damage::DamageTracker {
        &self.touched
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }
}

/// Combined pane-local host-pixel forcing state drained per frame.
pub struct PixelOverlay {
    layers: [OverlayLayer; 2],
    unbounded: bool,
}

impl PixelOverlay {
    /// Non-empty per-protocol overlay layers for this frame.
    #[inline]
    pub fn layers(&self) -> impl Iterator<Item = &OverlayLayer> {
        self.layers.iter().filter(|l| !l.is_empty())
    }

    #[inline]
    #[must_use]
    pub const fn is_unbounded(&self) -> bool {
        self.unbounded
    }

    /// Projects active pane-local pixel rects (and whole-pane fallback when
    /// unbounded) into clipped screen-space rectangles.
    pub fn push_screen_rects(&self, clipped: crate::layout::bsp::Rect, out: &mut Vec<crate::layout::bsp::Rect>) {
        for layer in self.layers() {
            for &r in layer.rects() {
                let sr = crate::layout::bsp::Rect::new(clipped.x + r.x, clipped.y + r.y, r.width, r.height)
                    .clip(clipped);
                if sr.width > 0 && sr.height > 0 {
                    out.push(sr);
                }
            }
        }
        if self.unbounded {
            out.push(clipped);
        }
    }
}

/// Partial state of a `OSC 99` notification awaiting its body payload.
#[derive(Clone)]
pub struct KittyNoteState {
    id: String,
    title: String,
}

impl HostBridge {
    /// Screen-clear / resize path: drop pane-local host-pixel envelopes.
    /// The compositor detects their removal declaratively via `sync_pixels`.
    #[inline]
    pub fn clear_pixels(&mut self) {
        self.for_each_pixel_source(|src| src.clear());
    }

    /// DCS capture arm: measures the payload and re-arms the lifecycle with
    /// the cell rect it covers (see `vte::sixel`).
    #[inline]
    pub(super) fn arm_sixel(
        &mut self,
        payload: &[u8],
        pos: crate::layout::bsp::GridPos,
        screen: crate::layout::bsp::GridSize,
        cell_px: crate::layout::bsp::CellPx,
    ) {
        self.sixel.arm_from_payload(payload, pos, screen, cell_px);
    }

    /// APC capture arm: parses the KV header (never the payload) and
    /// upserts the placement envelope (see `vte::graphics`).
    #[cfg_attr(not(feature = "kitty-graphics"), allow(dead_code))]
    #[inline]
    pub(super) fn arm_graphics(
        &mut self,
        header: &[u8],
        pos: crate::layout::bsp::GridPos,
        screen: crate::layout::bsp::GridSize,
        cell_px: crate::layout::bsp::CellPx,
    ) {
        self.graphics.note_place(header, pos, screen, cell_px);
    }

    #[cfg_attr(not(feature = "kitty-graphics"), allow(dead_code))]
    #[inline]
    pub(super) fn graphics_delete(&mut self, id: Option<u32>) {
        self.graphics.note_delete(id);
    }

    #[cfg_attr(not(feature = "kitty-graphics"), allow(dead_code))]
    #[inline]
    pub(super) fn graphics_delete_all(&mut self) {
        self.graphics.note_delete_all();
    }

    #[inline]
    #[must_use]
    pub fn graphics_is_empty(&self) -> bool {
        self.graphics.is_empty()
    }

    /// Pane-local rect currently carrying forwarded Sixel pixels.
    #[inline]
    #[must_use]
    pub fn sixel_overlay(&self) -> Option<crate::layout::bsp::Rect> {
        self.sixel.overlay()
    }

    /// Cell span writes gate forcing for BOTH pixel sources.
    #[inline]
    pub(super) fn note_span(&mut self, row: usize, span: crate::layout::geom::ColSpan) {
        self.for_each_pixel_source(|src| src.note_span_write(row, span.start, span.end));
    }

    #[inline]
    fn for_each_pixel_source(&mut self, mut f: impl FnMut(&mut dyn PixelSource)) {
        f(&mut self.sixel);
        f(&mut self.graphics);
    }

    fn drain_matching(&mut self, mut pred: impl FnMut(&HostEvent) -> bool) -> Vec<HostEvent> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.pending_events.len() {
            if pred(&self.pending_events[i]) {
                out.push(self.pending_events.remove(i));
            } else {
                i += 1;
            }
        }
        out
    }

    /// Drains only `HostEvent::Sixel` events, leaving other events intact.
    pub fn drain_sixels(&mut self) -> Vec<(GridPos, Vec<u8>)> {
        self.drain_matching(|e| matches!(e, HostEvent::Sixel { .. }))
            .into_iter()
            .filter_map(|e| match e {
                HostEvent::Sixel { pos, data } => Some((pos, data)),
                _ => None,
            })
            .collect()
    }

    /// Drains presentation and clipboard events for the active pane, leaving
    /// `HostEvent::Notification` queued for `Attention::flush`.
    pub fn drain_active_events(&mut self) -> Vec<HostEvent> {
        self.drain_matching(|e| !matches!(e, HostEvent::Notification { .. }))
    }

    /// Scroll-region content shift: pane-local coordinates go stale, and the
    /// scroll's wholesale row damage overwrites host pixels.
    #[inline]
    pub(super) fn disarm_pixels(&mut self) {
        self.for_each_pixel_source(|src| src.disarm());
    }

    /// Drains per-frame pane-local pixel overlay state (rects + touched rows)
    /// across both Sixel and Kitty/iTerm2 graphics sources.
    #[inline]
    pub fn take_pixels(&mut self) -> PixelOverlay {
        let (sixel_layer, sixel_unbounded) = self.sixel.take_layer();
        let (gfx_layer, gfx_unbounded) = self.graphics.take_layer();
        PixelOverlay {
            layers: [sixel_layer, gfx_layer],
            unbounded: sixel_unbounded || gfx_unbounded,
        }
    }

    #[inline]
    #[must_use]
    pub fn bell_latched(&self) -> bool {
        self.bell_latched
    }

    /// Set by the VTE execute path when the child rings BEL (docs/62).
    #[inline]
    pub(super) fn note_bell(&mut self) {
        self.bell_latched = true;
    }

    /// Consume the bell latch (returns whether a bell arrived since last take).
    #[inline]
    pub fn take_bell_latch(&mut self) -> bool {
        std::mem::take(&mut self.bell_latched)
    }
    #[inline]
    #[must_use]
    pub fn cwd(&self) -> Option<&PathBuf> {
        self.cwd.as_ref()
    }

    /// OSC 0/2 pane title (already tracked); used by Session for attention
    /// attribution since the host cannot know which pane spoke (docs/62).
    #[inline]
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }
    #[inline]
    #[must_use]
    pub fn osc9_progress(&self) -> Option<(u8, u8)> {
        self.osc9_progress
    }

    /// Snapshot of all sticky out-of-grid host mirrors for the active pane.
    #[inline]
    #[must_use]
    pub fn mirrors(&self) -> HostMirrors<'_> {
        HostMirrors {
            osc9_progress: self.osc9_progress,
            pointer_shape: self.pointer_shape.as_deref(),
        }
    }
    #[inline]
    #[must_use]
    pub(super) const fn color_scheme(&self) -> ColorScheme {
        self.color_scheme
    }
    #[inline]
    pub(super) fn set_color_scheme(&mut self, scheme: ColorScheme) {
        self.color_scheme = scheme;
    }
    #[inline]
    pub fn drain_events(&mut self) -> std::vec::Drain<'_, HostEvent> {
        self.pending_events.drain(..)
    }

    pub(super) fn push_event(&mut self, event: HostEvent) {
        if self.pending_events.len() < 96 {
            self.pending_events.push(event);
        }
    }

    #[cfg(test)]
    pub(crate) fn cwd_mut(&mut self) -> &mut Option<PathBuf> {
        &mut self.cwd
    }

    #[cfg(test)]
    pub(crate) fn semantic_prompts(&self) -> &[(usize, u8, Option<i32>)] {
        &self.semantic_prompts
    }
    #[cfg(test)]
    pub(crate) fn pointer_shape(&self) -> Option<&str> {
        self.pointer_shape.as_deref()
    }
    #[cfg(test)]
    pub(crate) fn pending_events(&self) -> &[HostEvent] {
        &self.pending_events
    }

    pub fn clear_on_reset(&mut self) {
        let color_scheme = self.color_scheme;
        *self = Self::default();
        self.color_scheme = color_scheme;
    }
}

/// Short-lived borrowing handler for OSC sequences (titles, CWD, hyperlinks, progress, clipboard, prompts).
pub(super) struct OscHandler<'a, R: ReplySink> {
    pub(super) host: &'a mut HostBridge,
    pub(super) extras: &'a mut CellExtras,
    pub(super) cursor: &'a mut CursorState,
    pub(super) scrollback_head: usize,
    pub(super) status_store: &'a mut ProgramStatus,
    pub(super) reply: R,
}

impl<R: ReplySink> OscHandler<'_, R> {
    fn sync_pen_flags(&mut self) {
        self.cursor.pen_mut().sync_template(self.extras.pen_flags());
    }

    fn dispatch_osc9(&mut self, payload: &[u8]) {
        // OSC 9 is a dual-purpose prefix:
        //   `9;4;<state>[;<progress>]` — ConEmu/Windows-Terminal progress bar
        //   `9;<text>`                 — iTerm2/Ghostty desktop notification
        // Other numeric-prefixed forms (`9;<n>;…`) are ignored host-side too.
        let Ok(s) = std::str::from_utf8(payload) else {
            return;
        };
        let mut parts = s.split(';');
        let first = parts.next().unwrap_or("");
        if first == "4" {
            let Some(state) = parts.next().and_then(|v| v.parse::<u8>().ok()) else {
                return;
            };
            let progress = parts
                .next()
                .and_then(|v| v.parse::<u8>().ok())
                .unwrap_or(0)
                .min(100);
            self.host.osc9_progress = if state == 0 {
                None
            } else {
                Some((state, progress))
            };
            return;
        }
        let numeric_family =
            first.bytes().next().is_some_and(|b| b.is_ascii_digit()) && parts.next().is_some();
        if !numeric_family && !s.is_empty() {
            // title is filled with pane context at the Session drain (docs/62).
            self.host.push_event(HostEvent::Notification {
                title: String::new(),
                msg: s.to_string(),
            });
        }
    }

    fn dispatch_osc133(&mut self, payload: &[u8]) {
        // OSC 133: Semantic Prompts (A, B, C, D[;code], L)
        let Ok(s) = std::str::from_utf8(payload) else {
            return;
        };
        let mut parts = s.split(';');
        let Some(&kind) = parts.next().and_then(|k| k.as_bytes().first()) else {
            return;
        };
        let exit_code = if kind == b'D' {
            parts.next().and_then(|c| c.parse::<i32>().ok())
        } else {
            None
        };
        if self.host.semantic_prompts.len() >= 256 {
            self.host.semantic_prompts.remove(0);
        }
        let abs_row = self.scrollback_head + self.cursor.row();
        self.host.semantic_prompts.push((abs_row, kind, exit_code));
    }

    fn dispatch_osc99(&mut self, payload: &[u8]) {
        // OSC 99 — Kitty desktop notifications (`OSC 99 ; i=ID:u=LVL:p=KIND ; text`).
        let Ok(s) = std::str::from_utf8(payload) else {
            return;
        };
        let Some((params_raw, text)) = s.split_once(';') else {
            return;
        };
        let mut id: Option<&str> = None;
        let mut kind = "title";
        let mut done = true; // `d=0` marks "more stages follow" (foot parity)
        for pair in params_raw.split(':') {
            match pair.split_once('=') {
                Some(("i", v)) => id = Some(v),
                Some(("p", v)) => kind = v,
                Some(("d", "0")) => done = false,
                _ => {}
            }
        }
        match (kind, done) {
            ("close", _) => self.host.kitty_note = None,
            ("body", _) => {
                let title = match self.host.kitty_note.take() {
                    Some(note) if id.is_none_or(|i| note.id == i) => note.title,
                    _ => String::new(),
                };
                self.host.push_event(HostEvent::Notification {
                    title,
                    msg: text.to_string(),
                });
            }
            (_, true) => {
                self.host.kitty_note = None;
                self.host.push_event(HostEvent::Notification {
                    title: String::new(),
                    msg: text.to_string(),
                });
            }
            (_, false) => {
                self.host.kitty_note = Some(KittyNoteState {
                    id: id.unwrap_or_default().to_string(),
                    title: text.to_string(),
                });
            }
        }
    }

    pub(super) fn dispatch(&mut self, osc_num: u32, payload: &[u8]) {
        match osc_num {
            7501 => {
                if let Some(cmd) = parse_osc_7501(payload) {
                    self.status_store.apply(cmd);
                }
            }
            7 => {
                // OSC 7: Current Working Directory (\x1b]7;file://hostname/path\x1b\)
                if let Ok(uri) = std::str::from_utf8(payload)
                    && let Some(path) = parse_osc_7_path(uri)
                {
                    self.host.cwd = Some(path);
                }
            }
            8 => {
                // OSC 8: Hyperlinks (\x1b]8;<params>;<uri>\x1b\)
                let Ok(s) = std::str::from_utf8(payload) else {
                    return;
                };
                let Some((_params, uri)) = s.split_once(';') else {
                    return;
                };
                self.extras.set_hyperlink(uri);
                self.sync_pen_flags();
            }
            9 => self.dispatch_osc9(payload),
            133 => self.dispatch_osc133(payload),
            777 => {
                // OSC 777;notify;<title>;<message>
                let Ok(s) = std::str::from_utf8(payload) else {
                    return;
                };
                let mut parts = s.splitn(3, ';');
                if parts.next() != Some("notify") {
                    return;
                }
                let title = parts.next().unwrap_or("").to_string();
                let msg = parts.next().unwrap_or("").to_string();
                self.host.push_event(HostEvent::Notification { title, msg });
            }
            99 => self.dispatch_osc99(payload),
            52 => {
                // OSC 52: Clipboard Manipulation (\x1b]52;c;<base64>\x1b\ or query \x1b]52;c;?\x1b\)
                let Ok(s) = std::str::from_utf8(payload) else {
                    return;
                };
                let Some((target, data)) = s.split_once(';') else {
                    return;
                };
                if data == "?" {
                    let response = format!("\x1b]52;{target};\x1b\\");
                    self.reply.write_reply(response.as_bytes());
                } else if !target.is_empty()
                    && !target.bytes().any(|b| b < 0x20 || b == 0x7f || b == b';')
                    && !data.bytes().any(|b| b < 0x20 || b == 0x7f)
                {
                    self.host.push_event(HostEvent::ClipboardWrite {
                        target: target.to_string(),
                        data: data.to_string(),
                    });
                }
            }
            0 | 2 => {
                if let Ok(title) = std::str::from_utf8(payload) {
                    self.host.title = title.to_string();
                }
            }
            22 => {
                // OSC 22: Pointer shape (Foot / Kitty / Neovim)
                if let Ok(shape) = std::str::from_utf8(payload) {
                    let shape_s = shape.to_string();
                    self.host.pointer_shape = if shape_s.is_empty() {
                        None
                    } else {
                        Some(shape_s.clone())
                    };
                    self.host.push_event(HostEvent::PointerShape(shape_s));
                }
            }
            10 => {
                if payload == b"?" {
                    self.reply.write_reply(b"\x1b]10;rgb:ffff/ffff/ffff\x1b\\");
                }
            }
            11 if payload == b"?" => {
                let (r, g, b) =
                    crate::term::pen::color::unpack_rgb(self.cursor.pen().bg).unwrap_or((0, 0, 0));
                let response =
                    format!("\x1b]11;rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x1b\\");
                self.reply.write_reply(response.as_bytes());
            }
            _ => {}
        }
    }
}

#[must_use]
pub fn parse_osc_7_path(uri: &str) -> Option<PathBuf> {
    let stripped = uri.strip_prefix("file://")?;
    let path_str = if let Some(idx) = stripped.find('/') {
        &stripped[idx..]
    } else {
        stripped
    };

    let decoded = url_decode(path_str);
    let p = PathBuf::from(decoded);
    if p.is_absolute() { Some(p) } else { None }
}

fn url_decode(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            let h1 = chars.next();
            let h2 = chars.next();
            if let (Some(c1), Some(c2)) = (h1, h2) {
                let hex = format!("{c1}{c2}");
                if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                    result.push(byte as char);
                    continue;
                }
                result.push('%');
                result.push(c1);
                result.push(c2);
                continue;
            }
        }
        result.push(ch);
    }
    result
}
