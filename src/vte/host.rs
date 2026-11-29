use std::path::PathBuf;

use crate::cell::{FLAG_HYPERLINK, FLAG_UL_COLOR};
use crate::osc_7501::{parse_osc_7501, PaneRecordStore};

use super::extras::CellExtras;
use super::screen::CursorState;
use super::write_pty_response;

/// Host-terminal & UI metadata emitted/tracked per pane (OSC titles, CWD, progress, Sixel, APC).
#[derive(Default)]
pub struct HostBridge {
    pub(super) title: String,
    pub(super) cwd: Option<PathBuf>,
    pub(super) semantic_prompts: Vec<(usize, u8, Option<i32>)>,
    pub(super) osc9_progress: Option<(u8, u8)>,
    pub(super) pending_notifications: Vec<(String, String)>,
    pub(super) pending_apc_forwards: Vec<Vec<u8>>,
    pub(super) pointer_shape: Option<String>,
    pub(super) pending_pointer_shape: Option<String>,
    pub(super) pending_sixels: Vec<Vec<u8>>,
    pub(super) is_light_theme: bool,
}

impl HostBridge {
    #[inline(always)]
    pub fn cwd(&self) -> Option<&PathBuf> { self.cwd.as_ref() }
    #[inline(always)]
    pub fn osc9_progress(&self) -> Option<(u8, u8)> { self.osc9_progress }
    #[inline(always)]
    pub fn set_light_theme(&mut self, is_light: bool) { self.is_light_theme = is_light; }
    #[inline(always)]
    pub fn drain_notifications(&mut self) -> std::vec::Drain<'_, (String, String)> {
        self.pending_notifications.drain(..)
    }
    #[inline(always)]
    pub fn drain_apc_forwards(&mut self) -> std::vec::Drain<'_, Vec<u8>> {
        self.pending_apc_forwards.drain(..)
    }
    #[inline(always)]
    pub fn take_pointer_shape(&mut self) -> Option<String> {
        self.pending_pointer_shape.take()
    }
    #[inline(always)]
    pub fn has_pending_sixels(&self) -> bool { !self.pending_sixels.is_empty() }
    #[inline(always)]
    pub fn drain_sixels(&mut self) -> std::vec::Drain<'_, Vec<u8>> {
        self.pending_sixels.drain(..)
    }

    #[cfg(test)]
    pub(crate) fn set_cwd(&mut self, cwd: Option<PathBuf>) {
        self.cwd = cwd;
    }

    pub fn clear_on_reset(&mut self) {
        let is_light = self.is_light_theme;
        *self = Self::default();
        self.is_light_theme = is_light;
    }
}

/// Short-lived borrowing handler for OSC sequences (titles, CWD, hyperlinks, progress, clipboard, prompts).
pub(super) struct OscHandler<'a> {
    pub(super) host: &'a mut HostBridge,
    pub(super) extras: &'a mut CellExtras,
    pub(super) cursor: &'a mut CursorState,
    pub(super) scrollback_head: usize,
    pub(super) status_store: &'a mut PaneRecordStore,
    pub(super) pty_master_fd: i32,
}

impl<'a> OscHandler<'a> {
    fn sync_pen_flags(&mut self) {
        self.cursor.pen.update_template();
        let mut flags = 0u8;
        if self.extras.ul_color != 0 {
            flags |= FLAG_UL_COLOR;
        }
        if self.extras.active_hyperlink.is_some() {
            flags |= FLAG_HYPERLINK;
        }
        self.cursor.pen.ascii_template.flags = flags;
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
                if let Ok(s) = std::str::from_utf8(payload) {
                    if let Some((_params, uri)) = s.split_once(';') {
                        if uri.is_empty() {
                            self.extras.active_hyperlink = None;
                        } else if let Some(idx) = self.extras.hyperlinks.iter().position(|u| u == uri) {
                            self.extras.active_hyperlink = Some(idx as u16);
                        } else if self.extras.hyperlinks.len() < u16::MAX as usize {
                            let idx = self.extras.hyperlinks.len() as u16;
                            self.extras.hyperlinks.push(uri.to_string());
                            self.extras.active_hyperlink = Some(idx);
                        }
                        self.sync_pen_flags();
                    }
                }
            }
            9 => {
                // OSC 9;4;<state>[;<progress>] — ConEmu/WT Progress Bar
                if let Ok(s) = std::str::from_utf8(payload) {
                    let mut parts = s.split(';');
                    if parts.next() == Some("4") {
                        if let Some(state) = parts.next().and_then(|v| v.parse::<u8>().ok()) {
                            let progress = parts.next().and_then(|v| v.parse::<u8>().ok()).unwrap_or(0).min(100);
                            self.host.osc9_progress = if state == 0 { None } else { Some((state, progress)) };
                        }
                    }
                }
            }
            133 => {
                // OSC 133: Semantic Prompts (A, B, C, D[;code], L)
                if let Ok(s) = std::str::from_utf8(payload) {
                    let mut parts = s.split(';');
                    if let Some(kind_str) = parts.next() {
                        if let Some(&kind) = kind_str.as_bytes().first() {
                            let exit_code = if kind == b'D' {
                                parts.next().and_then(|c| c.parse::<i32>().ok())
                            } else {
                                None
                            };
                            if self.host.semantic_prompts.len() >= 256 {
                                self.host.semantic_prompts.remove(0);
                            }
                            let abs_row = self.scrollback_head + self.cursor.row;
                            self.host.semantic_prompts.push((abs_row, kind, exit_code));
                        }
                    }
                }
            }
            777 => {
                // OSC 777;notify;<title>;<message>
                if let Ok(s) = std::str::from_utf8(payload) {
                    let mut parts = s.splitn(3, ';');
                    if parts.next() == Some("notify") {
                        let title = parts.next().unwrap_or("").to_string();
                        let msg = parts.next().unwrap_or("").to_string();
                        if self.host.pending_notifications.len() >= 16 {
                            self.host.pending_notifications.remove(0);
                        }
                        self.host.pending_notifications.push((title, msg));
                    }
                }
            }
            52 => {
                // OSC 52: Clipboard Manipulation (\x1b]52;c;<base64>\x1b\ or query \x1b]52;c;?\x1b\)
                if let Ok(s) = std::str::from_utf8(payload) {
                    if let Some((target, data)) = s.split_once(';') {
                        if data == "?" {
                            let response = format!("\x1b]52;{};\x1b\\", target);
                            write_pty_response(self.pty_master_fd, response.as_bytes());
                        }
                    }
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
                    self.host.pointer_shape = if shape_s.is_empty() { None } else { Some(shape_s.clone()) };
                    self.host.pending_pointer_shape = Some(shape_s);
                }
            }
            10 => {
                if payload == b"?" {
                    write_pty_response(self.pty_master_fd, b"\x1b]10;rgb:ffff/ffff/ffff\x1b\\");
                }
            }
            11 => {
                if payload == b"?" {
                    let (r, g, b) = match self.cursor.pen.bg {
                        c if (c & 0xFF_00_00_00) == crate::pen::color::TAG_RGB => {
                            let r = ((c >> 16) & 0xFF) as u8;
                            let g = ((c >> 8) & 0xFF) as u8;
                            let b = (c & 0xFF) as u8;
                            (r, g, b)
                        }
                        _ => (0, 0, 0),
                    };
                    let response = format!(
                        "\x1b]11;rgb:{:02x}{:02x}/{:02x}{:02x}/{:02x}{:02x}\x1b\\",
                        r, r, g, g, b, b
                    );
                    write_pty_response(self.pty_master_fd, response.as_bytes());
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
    if p.is_absolute() {
        Some(p)
    } else {
        None
    }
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
