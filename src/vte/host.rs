use std::path::PathBuf;

use crate::bsp::GridPos;
use crate::osc_7501::{PaneRecordStore, parse_osc_7501};

use super::ReplySink;
use super::extras::CellExtras;
use super::screen::CursorState;

/// Frame-transient host-terminal output event emitted during PTY parsing and drained on render.
#[derive(Debug, PartialEq, Eq)]
pub enum HostEvent {
    Notification { title: String, msg: String },
    ApcForward(Vec<u8>),
    PointerShape(String),
    Sixel { pos: GridPos, data: Vec<u8> },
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
    is_light_theme: bool,
    /// Pane-local Sixel lifecycle: emitted/clear latches and the host-covered
    /// cell rect, consolidated on one state machine (docs/63).
    sixel: crate::vte::sixel::SixelState,
    /// Pane-local Kitty/iTerm2 graphics ledger (docs/65): live placements as
    /// id -> (z, rect), forced-erase and clear-latch mirrors of sixel.
    graphics: crate::vte::graphics::GraphicsState,
    /// Level-latched BEL from this pane (docs/62). A latch, never a queue:
    /// bell floods stay O(1) and idempotent. Consumed by Session's attention
    /// drain via `take_bell_latch` following the `take_sixel_cleared` pattern.
    bell_latched: bool,
    /// Kitty desktop-notification two-stage accumulator (`OSC 99`), single slot
    /// like foot's `term->kitty_notification`; id changes replace it.
    kitty_note: Option<KittyNoteState>,
}

/// Partial state of a `OSC 99` notification awaiting its body payload.
#[derive(Clone)]
pub struct KittyNoteState {
    id: String,
    title: String,
}

impl HostBridge {
    /// Screen-clear path: both host-pixel sources drop their envelopes and
    /// raise the compositor full-invalidation latch.
    #[inline(always)]
    pub fn clear_sixel_if_emitted(&mut self) {
        self.sixel.note_screen_clear();
        self.graphics.note_screen_clear();
    }

    /// DCS capture arm: measures the payload and re-arms the lifecycle with
    /// the cell rect it covers (see `vte::sixel`).
    #[inline(always)]
    pub(super) fn arm_sixel(
        &mut self,
        payload: &[u8],
        pos: crate::bsp::GridPos,
        screen: crate::bsp::GridSize,
        cell_px: crate::bsp::CellPx,
    ) {
        self.sixel.arm_from_payload(payload, pos, screen, cell_px);
    }

    /// APC capture arm: parses the KV header (never the payload) and
    /// upserts the placement envelope (see `vte::graphics`).
    #[inline(always)]
    pub(super) fn arm_graphics(
        &mut self,
        header: &[u8],
        pos: crate::bsp::GridPos,
        screen: crate::bsp::GridSize,
        cell_px: crate::bsp::CellPx,
    ) {
        self.graphics
            .note_place(header, pos, screen, cell_px);
    }

    #[inline(always)]
    pub(super) fn graphics_delete(&mut self, id: Option<u32>) {
        self.graphics.note_delete(id);
    }

    #[inline(always)]
    pub(super) fn graphics_delete_all(&mut self) {
        self.graphics.note_delete_all();
    }

    #[inline(always)]
    pub fn graphics_is_empty(&self) -> bool {
        self.graphics.is_empty()
    }

    /// Copy of live placement rects for the render force-pass (docs/63-style,
    /// z-aware exactness deferred; over-counting unions are safe by design).
    #[inline(always)]
    pub fn graphics_rects(&self) -> crate::vte::graphics::RectList {
        self.graphics.snapshot_rects()
    }

    #[inline(always)]
    pub fn take_graphics_touched_rows(&mut self) -> crate::damage::DamageTracker {
        self.graphics.take_touched_rows()
    }

    /// Pane-local rect currently carrying forwarded Sixel pixels (docs/63).
    #[inline(always)]
    pub fn sixel_overlay(&self) -> Option<crate::bsp::Rect> {
        self.sixel.overlay()
    }

    /// Cell span writes gate forcing for BOTH pixel sources (docs/65:
    /// "sixel" in the name is historical — this is the overlay hook).
    #[inline(always)]
    pub(super) fn note_sixel_span_write(&mut self, row: usize, start_col: usize, end_col: usize) {
        self.sixel.note_span_write(row, start_col, end_col);
        self.graphics.note_span_write(row, start_col, end_col);
    }

    #[inline(always)]
    pub fn take_sixel_touched_rows(&mut self) -> crate::damage::DamageTracker {
        self.sixel.take_touched_rows()
    }

    /// Drains only `HostEvent::Sixel` events, leaving notifications/other events intact.
    pub fn drain_sixel_events(&mut self) -> Vec<(GridPos, Vec<u8>)> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.pending_events.len() {
            if matches!(self.pending_events[i], HostEvent::Sixel { .. }) {
                if let HostEvent::Sixel { pos, data } = self.pending_events.remove(i) {
                    out.push((pos, data));
                }
            } else {
                i += 1;
            }
        }
        out
    }

    /// Scroll-region content shift: pane-local coordinates go stale, and the
    /// scroll's wholesale row damage overwrites host pixels.
    #[inline(always)]
    pub(super) fn disarm_sixel_overlay(&mut self) {
        self.sixel.disarm();
        self.graphics.disarm();
    }

    /// Drains the overlay-clear latch of BOTH pixel sources (docs/65: the
    /// compositor's sixel invalidation is the generic "host may hold stale
    /// pixels" mechanism).
    #[inline(always)]
    pub fn take_sixel_cleared(&mut self) -> bool {
        let a = self.sixel.take_cleared();
        let b = self.graphics.take_cleared();
        a || b
    }

    /// Deliver a pane-tree lifecycle event to BOTH pixel owners (docs/65 §6).
    /// Exhaustive inside each owner, so a third pixel source must state what
    /// detach/resize/focus mean for it.
    #[inline(always)]
    pub fn note_tree_event(&mut self, ev: crate::tree_event::TreeEvent) {
        self.sixel.note_tree_event(ev);
        self.graphics.note_tree_event(ev);
    }

    #[inline(always)]
    pub fn bell_latched(&self) -> bool {
        self.bell_latched
    }

    /// Set by the VTE execute path when the child rings BEL (docs/62).
    #[inline(always)]
    pub(super) fn note_bell(&mut self) {
        self.bell_latched = true;
    }

    /// Consume the bell latch (returns whether a bell arrived since last take).
    #[inline(always)]
    pub fn take_bell_latch(&mut self) -> bool {
        std::mem::take(&mut self.bell_latched)
    }
    #[inline(always)]
    pub fn cwd(&self) -> Option<&PathBuf> {
        self.cwd.as_ref()
    }

    /// OSC 0/2 pane title (already tracked); used by Session for attention
    /// attribution since the host cannot know which pane spoke (docs/62).
    #[inline(always)]
    pub fn title(&self) -> &str {
        &self.title
    }
    #[inline(always)]
    pub fn osc9_progress(&self) -> Option<(u8, u8)> {
        self.osc9_progress
    }
    #[inline(always)]
    pub fn is_light_theme(&self) -> bool {
        self.is_light_theme
    }
    #[inline(always)]
    pub fn set_light_theme(&mut self, is_light: bool) {
        self.is_light_theme = is_light;
    }
    #[inline(always)]
    pub fn drain_events(&mut self) -> std::vec::Drain<'_, HostEvent> {
        self.pending_events.drain(..)
    }

    pub(super) fn push_event(&mut self, event: HostEvent) {
        if self.pending_events.len() < 96 {
            self.pending_events.push(event);
        }
    }

    #[cfg(test)]
    pub(crate) fn set_cwd(&mut self, cwd: Option<PathBuf>) {
        self.cwd = cwd;
    }

    #[cfg(test)]
    pub(crate) fn semantic_prompts(&self) -> &[(usize, u8, Option<i32>)] {
        &self.semantic_prompts
    }
    pub(crate) fn pointer_shape(&self) -> Option<&str> {
        self.pointer_shape.as_deref()
    }
    #[cfg(test)]
    pub(crate) fn pending_events(&self) -> &[HostEvent] {
        &self.pending_events
    }

    pub fn clear_on_reset(&mut self) {
        let is_light = self.is_light_theme;
        *self = Self::default();
        self.is_light_theme = is_light;
    }
}

/// Short-lived borrowing handler for OSC sequences (titles, CWD, hyperlinks, progress, clipboard, prompts).
pub(super) struct OscHandler<'a, R: ReplySink> {
    pub(super) host: &'a mut HostBridge,
    pub(super) extras: &'a mut CellExtras,
    pub(super) cursor: &'a mut CursorState,
    pub(super) scrollback_head: usize,
    pub(super) status_store: &'a mut PaneRecordStore,
    pub(super) reply: R,
}

impl<'a, R: ReplySink> OscHandler<'a, R> {
    fn sync_pen_flags(&mut self) {
        self.cursor.pen.update_template();
        self.cursor.pen.ascii_template.flags = self.extras.pen_flags();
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
                if let Ok(uri) = std::str::from_utf8(payload) {
                    if let Some(path) = parse_osc_7_path(uri) {
                        self.host.cwd = Some(path);
                    }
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
            9 => {
                // OSC 9 is a dual-purpose prefix:
                //   `9;4;<state>[;<progress>]` — ConEmu/Windows-Terminal progress bar
                //   `9;<text>`                 — iTerm2/Ghostty desktop notification
                // Other numeric-prefixed forms (`9;<n>;…`) are the ConEmu taskbar
                // family and ignored host-side too (mirrors foot `osc.c:1383`).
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
                let numeric_family = first.bytes().next().is_some_and(|b| b.is_ascii_digit())
                    && parts.next().is_some();
                if !numeric_family && !s.is_empty() {
                    // title is filled with pane context at the Session drain (docs/62).
                    self.host.push_event(HostEvent::Notification {
                        title: String::new(),
                        msg: s.to_string(),
                    });
                }
            }
            133 => {
                // OSC 133: Semantic Prompts (A, B, C, D[;code], L)
                let Ok(s) = std::str::from_utf8(payload) else {
                    return;
                };
                let mut parts = s.split(';');
                let Some(kind_str) = parts.next() else {
                    return;
                };
                let Some(&kind) = kind_str.as_bytes().first() else {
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
                let abs_row = self.scrollback_head + self.cursor.pos.row;
                self.host.semantic_prompts.push((abs_row, kind, exit_code));
            }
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
            99 => {
                // OSC 99 — Kitty desktop notifications (`OSC 99 ; i=ID:u=LVL:p=KIND ; text`).
                // Two-stage (identity/title, then `p=body`) normalizes into one
                // Notification on the body arrival; `d=1` completes in one stage.
                // Single accumulator slot with id-mismatch discard, mirroring foot.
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
                        _ => {} // u=, f=, w=, a= carry host hint semantics we do not model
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
                    // Single-stage (`d=1` or no `d`): the payload is the message.
                    (_, true) => {
                        self.host.kitty_note = None;
                        self.host.push_event(HostEvent::Notification {
                            title: String::new(),
                            msg: text.to_string(),
                        });
                    }
                    // `d=0` title stage: accumulate until the body arrives.
                    (_, false) => {
                        self.host.kitty_note = Some(KittyNoteState {
                            id: id.unwrap_or_default().to_string(),
                            title: text.to_string(),
                        });
                    }
                }
            }
            52 => {
                // OSC 52: Clipboard Manipulation (\x1b]52;c;<base64>\x1b\ or query \x1b]52;c;?\x1b\)
                let Ok(s) = std::str::from_utf8(payload) else {
                    return;
                };
                let Some((target, data)) = s.split_once(';') else {
                    return;
                };
                if data == "?" {
                    let response = format!("\x1b]52;{};\x1b\\", target);
                    self.reply.write_reply(response.as_bytes());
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
            11 => {
                if payload == b"?" {
                    let (r, g, b) =
                        crate::pen::color::unpack_rgb(self.cursor.pen.bg).unwrap_or((0, 0, 0));
                    let response = format!(
                        "\x1b]11;rgb:{:02x}{:02x}/{:02x}{:02x}/{:02x}{:02x}\x1b\\",
                        r, r, g, g, b, b
                    );
                    self.reply.write_reply(response.as_bytes());
                }
            }
            _ => {}
        }
    }
}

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
                let hex = format!("{}{}", c1, c2);
                if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                    result.push(byte as char);
                    continue;
                } else {
                    result.push('%');
                    result.push(c1);
                    result.push(c2);
                    continue;
                }
            }
        }
        result.push(ch);
    }
    result
}
