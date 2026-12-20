#[cfg(feature = "osc-7501")]
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramState {
    Idle,
    Working {
        progress: Option<u8>,
    },
    Done,
    Blocked {
        kind: Option<BlockedKind>,
        progress: Option<u8>,
    },
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockedKind {
    Permission,
    Question,
    Auth,
}

impl BlockedKind {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            BlockedKind::Permission => "permission",
            BlockedKind::Question => "question",
            BlockedKind::Auth => "auth",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramRecord {
    pub id: String, // Empty string = root record
    pub state: ProgramState,
    pub app: Option<String>,
    pub title: Option<String>,
    pub msg: Option<String>,
}

#[cfg(feature = "osc-7501")]
#[derive(Debug, Clone)]
pub struct ProgramStatus {
    primary: Option<ProgramRecord>,
    tasks: HashMap<String, ProgramRecord>,
}

#[cfg(not(feature = "osc-7501"))]
#[derive(Debug, Clone, Default)]
pub struct ProgramStatus;

#[cfg(not(feature = "osc-7501"))]
impl ProgramStatus {
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    #[inline]
    pub fn apply(&mut self, _: Osc7501Command) {}

    #[inline]
    #[must_use]
    pub const fn most_urgent_state(&self) -> Option<ProgramState> {
        None
    }

    #[inline]
    #[must_use]
    pub const fn display_name(&self) -> Option<&str> {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Osc7501Command {
    FeatureQuery,
    Report(ProgramRecord),
    Clear { id: Option<String> },
}

/// Unified per-pane attention urgency (docs/62). Ordinal on purpose:
/// discriminant IS priority, so `max()` composes sources — Bell (explicit
/// user signal) outranks every program state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Urgency {
    Working = 2,
    Done = 3,
    Error = 4,
    Blocked = 5,
    Bell = 6,
}

impl Urgency {
    #[must_use]
    pub fn from_state(state: ProgramState) -> Option<Self> {
        match state {
            ProgramState::Blocked { .. } => Some(Self::Blocked),
            ProgramState::Error => Some(Self::Error),
            ProgramState::Done => Some(Self::Done),
            ProgramState::Working { .. } => Some(Self::Working),
            ProgramState::Idle => None,
        }
    }

    #[must_use]
    pub fn glyph(self) -> char {
        match self {
            Self::Bell => '●',
            Self::Blocked => '⚠',
            Self::Error => '✗',
            Self::Done => '✓',
            Self::Working => '⏳',
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bell => "bell",
            Self::Blocked => "blocked",
            Self::Error => "error",
            Self::Done => "done",
            Self::Working => "working",
        }
    }
}

#[cfg(feature = "osc-7501")]
impl ProgramStatus {
    #[must_use]
    pub fn new() -> Self {
        Self {
            primary: None,
            tasks: HashMap::new(),
        }
    }

    #[inline]
    #[must_use]
    pub fn display_name(&self) -> Option<&str> {
        self.primary
            .as_ref()
            .and_then(|r| r.app.as_deref().or(r.title.as_deref()))
    }

    pub fn apply(&mut self, cmd: Osc7501Command) {
        match cmd {
            Osc7501Command::FeatureQuery => {}
            Osc7501Command::Clear { id } => match id {
                None => {
                    self.primary = None;
                    self.tasks.clear();
                }
                Some(prefix) => {
                    if prefix.is_empty() {
                        self.primary = None;
                    } else {
                        self.tasks.retain(|k, _| !k.starts_with(&prefix));
                    }
                }
            },
            Osc7501Command::Report(record) => {
                if record.id.is_empty() {
                    self.primary = Some(record);
                } else {
                    if self.tasks.len() >= 64
                        && let Some(first_key) = self.tasks.keys().next().cloned()
                    {
                        self.tasks.remove(&first_key);
                    }
                    self.tasks.insert(record.id.clone(), record);
                }
            }
        }
    }

    #[must_use]
    pub fn urgency_score(state: ProgramState) -> u8 {
        match state {
            ProgramState::Blocked { .. } => 5,
            ProgramState::Error => 4,
            ProgramState::Done => 3,
            ProgramState::Working { .. } => 2,
            ProgramState::Idle => 1,
        }
    }

    #[must_use]
    pub fn most_urgent_state(&self) -> Option<ProgramState> {
        let mut best: Option<ProgramState> = self.primary.as_ref().map(|r| r.state);
        for rec in self.tasks.values() {
            if let Some(curr) = best {
                if Self::urgency_score(rec.state) > Self::urgency_score(curr) {
                    best = Some(rec.state);
                }
            } else {
                best = Some(rec.state);
            }
        }
        best
    }

    pub fn on_shell_prompt_or_exit(&mut self) {
        if let Some(r) = &self.primary {
            match r.state {
                ProgramState::Working { .. } | ProgramState::Blocked { .. } => {
                    self.primary = None;
                }
                _ => {}
            }
        }
        self.tasks
            .retain(|_, r| matches!(r.state, ProgramState::Done | ProgramState::Error));
    }

    pub fn on_full_reset(&mut self) {
        self.primary = None;
        self.tasks.clear();
    }

    #[must_use]
    pub fn format_status_badge(&self) -> Option<String> {
        let state = self.most_urgent_state()?;
        let s = match state {
            ProgramState::Working { progress } => {
                if let Some(p) = progress {
                    format!("working {p}%")
                } else {
                    "working".to_string()
                }
            }
            ProgramState::Blocked { kind, .. } => {
                if let Some(k) = kind {
                    format!("!blocked: {}", k.as_str())
                } else {
                    "!blocked".to_string()
                }
            }
            ProgramState::Done => "done".to_string(),
            ProgramState::Error => "error".to_string(),
            ProgramState::Idle => return None,
        };
        Some(s)
    }
}

#[cfg(feature = "osc-7501")]
impl Default for ProgramStatus {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "osc-7501")]
fn parse_program_state(
    state: &str,
    kind_str: Option<&str>,
    progress_val: Option<u8>,
) -> Option<ProgramState> {
    match state {
        "idle" => Some(ProgramState::Idle),
        "working" => Some(ProgramState::Working {
            progress: progress_val,
        }),
        "done" => Some(ProgramState::Done),
        "error" => Some(ProgramState::Error),
        "blocked" => {
            let kind = match kind_str {
                Some("permission") => Some(BlockedKind::Permission),
                Some("question") => Some(BlockedKind::Question),
                Some("auth") => Some(BlockedKind::Auth),
                _ => None,
            };
            Some(ProgramState::Blocked {
                kind,
                progress: progress_val,
            })
        }
        _ => None,
    }
}

#[cfg(feature = "osc-7501")]
pub fn parse_osc_7501(payload: &[u8]) -> Option<Osc7501Command> {
    if payload.is_empty() || payload.len() > 4096 {
        return None;
    }

    let s = std::str::from_utf8(payload).ok()?.trim();
    if s == "?" {
        return Some(Osc7501Command::FeatureQuery);
    }

    let mut state_str: Option<&str> = None;
    let mut id_str: Option<&str> = None;
    let mut kind_str: Option<&str> = None;
    let mut progress_val: Option<u8> = None;
    let mut app_str: Option<&str> = None;
    let mut title_str: Option<String> = None;
    let mut msg_str: Option<String> = None;

    for pair in s.split(':') {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let Some((key, val)) = pair.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        if key.len() > 16 {
            continue;
        }

        match key {
            "state" => state_str = Some(val),
            "id" => {
                if val.len() <= 128 && validate_id(val) {
                    id_str = Some(val);
                } else {
                    return None;
                }
            }
            "kind" => kind_str = Some(val),
            "progress" => {
                if let Ok(p) = val.parse::<u8>()
                    && p <= 100
                {
                    progress_val = Some(p);
                }
            }
            "app" => {
                if val.len() <= 32
                    && val.chars().all(|c| {
                        c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '+' || c == '-'
                    })
                {
                    app_str = Some(val);
                }
            }
            "title" => {
                if val.len() <= 256 {
                    let decoded = decode_base64_safe(val, 192)?;
                    title_str = Some(decoded);
                } else {
                    return None;
                }
            }
            "msg" => {
                if val.len() <= 2732 {
                    let decoded = decode_base64_safe(val, 2048)?;
                    msg_str = Some(decoded);
                } else {
                    return None;
                }
            }
            _ => {}
        }
    }

    let state = state_str?;
    if state == "clear" {
        return Some(Osc7501Command::Clear {
            id: id_str.map(str::to_string),
        });
    }

    let parsed_state = parse_program_state(state, kind_str, progress_val)?;

    Some(Osc7501Command::Report(ProgramRecord {
        id: id_str.unwrap_or("").to_string(),
        state: parsed_state,
        app: app_str.map(str::to_string),
        title: title_str,
        msg: msg_str,
    }))
}

#[cfg(feature = "osc-7501")]
fn decode_base64_safe(encoded: &str, max_decoded_len: usize) -> Option<String> {
    let bytes = decode_base64_bytes(encoded.as_bytes())?;
    if bytes.len() > max_decoded_len {
        return None;
    }
    let s = String::from_utf8(bytes).ok()?;
    for c in s.chars() {
        let u = c as u32;
        if (u <= 0x1F) || (u == 0x7F) || (0x80..=0x9F).contains(&u) {
            return None;
        }
    }
    Some(s)
}

#[cfg(feature = "osc-7501")]
fn decode_base64_bytes(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() * 3) / 4);
    let mut buf = 0u32;
    let mut bits = 0;

    for &b in input {
        if b == b'=' {
            break;
        }
        let val = u32::from(match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b' ' | b'\r' | b'\n' | b'\t' => continue,
            _ => return None,
        });

        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            // `bits` was just decremented by 8, so `buf >> bits` holds at
            // most the 8 bits that leave; the mask states that instead of an
            // `as u8` silently dropping anything above.
            out.push(((buf >> bits) & 0xFF) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(feature = "osc-7501")]
fn validate_id(id: &str) -> bool {
    let segments: Vec<&str> = id.split('/').collect();
    if segments.is_empty() || segments.len() > 8 {
        return false;
    }
    for seg in segments {
        if seg.is_empty() || seg.len() > 32 {
            return false;
        }
        if !seg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '+' || c == '-')
        {
            return false;
        }
    }
    true
}

#[cfg(not(feature = "osc-7501"))]
#[inline]
#[must_use]
pub const fn parse_osc_7501(_: &[u8]) -> Option<Osc7501Command> {
    None
}

#[cfg(all(test, feature = "osc-7501"))]
mod tests {
    use super::*;

    #[test]
    fn test_osc_7501_rfc_terraform() {
        let terraform_payload = b"state=blocked:kind=permission:app=terraform:msg=QXBwbHkgMyB0byBhZGQsIDEgdG8gY2hhbmdlLCAwIHRvIGRlc3Ryb3k/";
        let cmd = parse_osc_7501(terraform_payload).unwrap();
        match cmd {
            Osc7501Command::Report(rec) => {
                assert_eq!(rec.app.as_deref(), Some("terraform"));
                assert_eq!(
                    rec.state,
                    ProgramState::Blocked {
                        kind: Some(BlockedKind::Permission),
                        progress: None
                    }
                );
                assert_eq!(
                    rec.msg.as_deref(),
                    Some("Apply 3 to add, 1 to change, 0 to destroy?")
                );
            }
            _ => panic!("Expected Report"),
        }
    }
}
