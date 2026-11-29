use crate::parser::CsiParams;

use super::host::HostBridge;
use super::write_pty_response;

fn decode_hex_bytes(hex: &[u8]) -> Option<Vec<u8>> {
    if hex.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in hex.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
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
pub(super) struct DcsApcHandler<'a> {
    pub(super) host: &'a mut HostBridge,
    pub(super) pty_master_fd: i32,
}

impl<'a> DcsApcHandler<'a> {
    pub(super) fn dispatch_apc(&mut self, payload: &[u8]) {
        if payload.first() == Some(&b'G') {
            let header = payload[1..].split(|&b| b == b';').next().unwrap_or(b"");
            let mut action = b't';
            let mut id: u32 = 0;
            let mut quiet: u8 = 0;
            if let Ok(hdr_str) = std::str::from_utf8(header) {
                for kv in hdr_str.split(',') {
                    if let Some((k, v)) = kv.split_once('=') {
                        match k {
                            "a" => action = v.as_bytes().first().copied().unwrap_or(b't'),
                            "i" => id = v.parse::<u32>().unwrap_or(0),
                            "q" => quiet = v.parse::<u8>().unwrap_or(0),
                            _ => {}
                        }
                    }
                }
            }
            if action == b'q' {
                if quiet < 2 {
                    let resp = format!("\x1b_Gi={};OK\x1b\\", id);
                    write_pty_response(self.pty_master_fd, resp.as_bytes());
                }
            } else if self.host.pending_apc_forwards.len() < 64 {
                self.host.pending_apc_forwards.push(payload.to_vec());
            }
            log::trace!("Kitty Graphics APC action={} id={} ({} bytes)", action as char, id, payload.len());
        }
    }

    pub(super) fn dispatch_dcs(&mut self, params: &CsiParams, intermediates: &[u8], action: u8, payload: &[u8]) {
        // Sixel Graphics: DCS P1 ; P2 ; P3 q <sixel_data> ST
        if intermediates.is_empty() && action == b'q' {
            if self.host.pending_sixels.len() < 16 {
                let mut seq = Vec::with_capacity(payload.len() + 24);
                seq.extend_from_slice(b"\x1bP");
                for idx in 0..params.len() {
                    if idx > 0 {
                        seq.push(b';');
                    }
                    seq.extend_from_slice(params.values[idx].to_string().as_bytes());
                }
                seq.push(b'q');
                seq.extend_from_slice(payload);
                seq.extend_from_slice(b"\x1b\\");
                self.host.pending_sixels.push(seq);
            }
            return;
        }
        // XTGETTCAP: DCS + q <hex-cap>[;<hex-cap>...] ST
        if intermediates == b"+" && action == b'q' {
            for hex_cap in payload.split(|&b| b == b';') {
                if hex_cap.is_empty() {
                    continue;
                }
                let cap_bytes = match decode_hex_bytes(hex_cap) {
                    Some(b) => b,
                    None => continue,
                };
                let hex_key = std::str::from_utf8(hex_cap).unwrap_or("");
                let val: Option<&[u8]> = match cap_bytes.as_slice() {
                    b"TN" | b"name" => Some(b"smux"),
                    b"RGB" => Some(b"8/8/8"),
                    b"Tc" | b"Sync" | b"Smulx" => Some(b""),
                    _ => None,
                };
                let resp = match val {
                    Some(v) if v.is_empty() => format!("\x1bP1+r{}\x1b\\", hex_key),
                    Some(v) => format!("\x1bP1+r{}={}\x1b\\", hex_key, encode_hex_bytes(v)),
                    None => format!("\x1bP0+r{}\x1b\\", hex_key),
                };
                write_pty_response(self.pty_master_fd, resp.as_bytes());
            }
        }
    }
}
