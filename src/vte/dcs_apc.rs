use std::sync::OnceLock;

use crate::layout::bsp::{CellPx, GridPos, GridSize};
use crate::parser::CsiParams;

use super::ReplySink;
use super::host::{HostBridge, HostEvent};

pub(super) fn host_supports_kitty_graphics() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        if std::env::var_os("KITTY_WINDOW_ID").is_some() {
            return true;
        }
        let term = std::env::var("TERM").unwrap_or_default();
        if term.contains("kitty") || term.contains("ghostty") || term.contains("wezterm") {
            return true;
        }
        let prog = std::env::var("TERM_PROGRAM").unwrap_or_default();
        matches!(prog.as_str(), "kitty" | "ghostty" | "WezTerm")
    })
}

fn decode_hex_bytes(hex: &[u8]) -> Option<Vec<u8>> {
    if hex.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_chunks::<2>().0 {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        // `hi`/`lo` are 4-bit nibbles, so the composed byte cannot overflow;
        // the mask makes that a property of the expression, not the caller.
        out.push(crate::layout::geom::param32((hi << 4) | lo));
    }
    Some(out)
}

fn encode_hex_bytes(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

/// Short-lived borrowing handler for DCS (Sixel, XTGETTCAP) and APC (Kitty Graphics) sequences.
pub(super) struct DcsApcHandler<'a, R: ReplySink> {
    pub(super) host: &'a mut HostBridge,
    pub(super) reply: R,
    pub(super) cursor_pos: GridPos,
    #[cfg_attr(not(feature = "kitty-graphics"), allow(dead_code))]
    pub(super) kitty_graphics: bool,
    pub(super) cell_px: CellPx,
    pub(super) screen: GridSize,
}

impl<R: ReplySink> DcsApcHandler<'_, R> {
    pub(super) fn dispatch_apc(&mut self, payload: &[u8]) {
        #[cfg(feature = "kitty-graphics")]
        if payload.first() == Some(&b'G') {
            if !self.kitty_graphics {
                return;
            }
            // KV header only (KvHeader::parse stops at the payload ';'):
            // O(header), never O(image bytes).
            let kv = crate::vte::graphics::KvHeader::parse(&payload[1..]);
            let action = kv.action.unwrap_or(b't');
            if action == b'q' {
                if kv.quiet < 2 {
                    let resp = format!("\x1b_Gi={};OK\x1b\\", kv.id.unwrap_or(0));
                    self.reply.write_reply(resp.as_bytes());
                }
            } else {
                self.host
                    .push_event(HostEvent::ApcForward(payload.to_vec()));
                // Lifecycle ledger (docs/65, vte/graphics.rs): placement ops
                // arm envelopes; delete/erase ops close them. The bytes above
                // still reach the host verbatim either way.
                match action {
                    b'p' | b'f' | b't' => self.host.track_graphics(
                        &payload[1..],
                        self.cursor_pos,
                        self.screen,
                        self.cell_px,
                    ),
                    b'd' | b'e' => {
                        self.host.graphics_delete(kv.id.filter(|i| *i != 0));
                    }
                    b'c' => self.host.graphics_delete_all(),
                    _ => {}
                }
            }
            log::trace!(
                "Kitty Graphics APC action={} id={:?} ({} bytes)",
                action as char,
                kv.id,
                payload.len()
            );
        }
        #[cfg(not(feature = "kitty-graphics"))]
        let _ = payload;
    }

    pub(super) fn dispatch_dcs(
        &mut self,
        params: &CsiParams,
        intermediates: &[u8],
        action: u8,
        payload: &[u8],
    ) {
        // Sixel Graphics: DCS P1 ; P2 ; P3 q <sixel_data> ST
        if cfg!(feature = "sixel") && intermediates.is_empty() && action == b'q' {
            let mut seq = Vec::with_capacity(payload.len() + 24);
            seq.extend_from_slice(b"\x1bP");
            for (idx, &value) in params.used().iter().enumerate() {
                if idx > 0 {
                    seq.push(b';');
                }
                seq.extend_from_slice(value.to_string().as_bytes());
            }
            seq.push(b'q');
            seq.extend_from_slice(payload);
            seq.extend_from_slice(b"\x1b\\");
            // Track host-side coverage so the next render force-reemits over
            // it; foot then deletes the graphics the app meant to erase.
            self.host
                .track_sixel(payload, self.cursor_pos, self.screen, self.cell_px);
            self.host.push_event(HostEvent::Sixel {
                pos: self.cursor_pos,
                data: seq,
            });
            return;
        }
        // XTGETTCAP: DCS + q <hex-cap>[;<hex-cap>...] ST
        if intermediates == b"+" && action == b'q' {
            for hex_cap in payload.split(|&b| b == b';') {
                if hex_cap.is_empty() {
                    continue;
                }
                let Some(cap_bytes) = decode_hex_bytes(hex_cap) else {
                    continue;
                };
                let hex_key = std::str::from_utf8(hex_cap).unwrap_or("");
                let val: Option<&[u8]> = match cap_bytes.as_slice() {
                    b"TN" | b"name" => Some(b"smux"),
                    b"RGB" => Some(b"8/8/8"),
                    b"Tc" | b"Sync" | b"Smulx" => Some(b""),
                    _ => None,
                };
                let resp = match val {
                    // Supported, no value (Tc/Smulx): a bare success reply. The
                    // slice pattern says "empty" where a guard could only imply it.
                    Some([]) => format!("\x1bP1+r{hex_key}\x1b\\"),
                    Some(v) => format!("\x1bP1+r{}={}\x1b\\", hex_key, encode_hex_bytes(v)),
                    None => format!("\x1bP0+r{hex_key}\x1b\\"),
                };
                self.reply.write_reply(resp.as_bytes());
            }
        }
    }
}
