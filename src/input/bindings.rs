use crate::layout::geom::count;
// Keybinding engine: an arena-backed **byte-sequence trie** compiled once at
// startup from built-in defaults layered with `$XDG_CONFIG_HOME/smux/keybinds.toml`.
//
// Matching model:
//   - stdin bytes traverse the trie one at a time (`process_byte`).
//   - Idle bytes (not any bound sequence's first byte) take a direct-index
//     `root_next[byte]` array load and pass straight through to the child —
//     the hot path is unchanged from the old flat prefix table.
//   - A partial match is a node index; longest-match-wins at dead ends.
//   - A dead end with no completed action replays the buffered prefix bytes to
//     the child (`PassThrough`) and re-processes the current byte from the root,
//     so custom bindings that are prefixes of escape sequences never corrupt
//     unrelated input.
//
// Users describe bindings as key *tokens* ("C-b", "S-Up", "%"); the expander
// below is the single source of truth that turns tokens into wire bytes
// (arrows expand to every CSI/SS3 wire form the terminal may deliver).

use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    SplitVertical,
    SplitHorizontal,
    NewTab,
    CloseTab,
    ClosePane,
    ForceClosePane,
    NextTab,
    PrevTab,
    SelectTab(u8),
    FocusNextPane,
    FocusPaneLeft,
    FocusPaneRight,
    FocusPaneUp,
    FocusPaneDown,
    ResizePaneLeft,
    ResizePaneRight,
    ResizePaneUp,
    ResizePaneDown,
    ToggleZoom,
    EnterCopyMode,
    PasteBuffer,
    RenameTab,
    Detach,
    ChooseTree,
    Redraw,
    StashPane,
    ToggleSplit,
    SwapPane,
    /// Send one raw byte to the child PTY (used by double-prefix escapes,
    /// e.g. `C-b C-b` sends a literal 0x02 / XON-style byte into apps).
    SendLiteral(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    PassThrough(u8),
    Execute(Action),
}

const ROOT: u32 = 0;
const NONE: u32 = u32::MAX;

#[derive(Debug, Clone, Copy)]
struct Edge {
    byte: u8,
    child: u32,
}

#[derive(Debug, Clone, Copy)]
struct TrieNode {
    edge_start: u32,
    edge_count: u32,
    action: Option<Action>,
}

#[derive(Default)]
struct DraftNode {
    kids: BTreeMap<u8, u32>,
    action: Option<Action>,
}

pub struct KeyEngine {
    nodes: Vec<TrieNode>,
    edges: Vec<Edge>,
    /// Direct-index first-byte dispatch: root children, O(1) hot path.
    root_next: [u32; 256],
    /// Current trie node (0 = idle). Replaces the old `KeyState` enum, the
    /// second-prefix flag, and the hardcoded arrow if-chains.
    node: u32,
    /// Longest completed action seen along the pending path.
    pending_action: Option<Action>,
    /// Bytes consumed by the current partial match, for dead-end replay.
    pending_buf: Vec<u8>,
    pub resize_step: u16,
    pub performance: crate::ui::scheduler::PerformanceConfig,
}

impl KeyEngine {
    pub fn build(bindings: impl IntoIterator<Item = (Vec<u8>, Action)>, resize_step: u16) -> Self {
        let mut draft: Vec<DraftNode> = vec![DraftNode::default()];

        for (seq, action) in bindings {
            if seq.is_empty() {
                continue;
            }
            let mut cur: usize = 0;
            for &b in &seq {
                let next = if let Some(&n) = draft[cur].kids.get(&b) {
                    n
                } else {
                    let n = count(draft.len());
                    draft.push(DraftNode::default());
                    draft[cur].kids.insert(b, n);
                    n
                };
                cur = next as usize;
            }
            draft[cur].action = Some(action);
        }

        // Freeze the draft into flat, cache-friendly arrays. Children stay
        // sorted by byte (BTreeMap), so lookups are binary searches.
        let mut nodes = Vec::with_capacity(draft.len());
        let mut edges: Vec<Edge> = Vec::new();

        for d in &draft {
            let start = count(edges.len());
            for (&byte, &child) in &d.kids {
                edges.push(Edge { byte, child });
            }
            nodes.push(TrieNode {
                edge_start: start,
                edge_count: count(edges.len()) - start,
                action: d.action,
            });
        }

        let mut root_next = [NONE; 256];
        let root = nodes[0];
        for e in &edges[root.edge_start as usize..(root.edge_start + root.edge_count) as usize] {
            root_next[e.byte as usize] = e.child;
        }

        Self {
            nodes,
            edges,
            root_next,
            node: ROOT,
            pending_action: None,
            pending_buf: Vec::new(),
            resize_step,
            performance: crate::ui::scheduler::PerformanceConfig::default(),
        }
    }

    #[inline]
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.node == ROOT
    }

    /// Abandon any partial match (called when a modal prompt takes over input).
    pub fn reset(&mut self) {
        self.node = ROOT;
        self.pending_action = None;
        self.pending_buf.clear();
    }

    /// True when the chunk contains a byte that starts any bound sequence;
    /// used to skip the atomic PTY-write fast path.
    #[inline]
    #[must_use]
    pub fn touches_root(&self, bytes: &[u8]) -> bool {
        bytes.iter().any(|&b| self.root_next[b as usize] != NONE)
    }

    #[inline]
    fn find_child(&self, node: u32, byte: u8) -> Option<u32> {
        let nd = self.nodes[node as usize];
        let lo = nd.edge_start as usize;
        let hi = lo + nd.edge_count as usize;
        self.edges[lo..hi]
            .binary_search_by_key(&byte, |e| e.byte)
            .map(|i| self.edges[lo + i].child)
            .ok()
    }

    fn descend<E: FnMut(InputEvent)>(&mut self, n: u32, emit: &mut E) {
        self.node = n;
        let nd = self.nodes[n as usize];
        self.pending_action = nd.action;
        // Leaf with action: complete immediately, no reason to wait.
        if nd.action.is_some() && nd.edge_count == 0 {
            let a = self.pending_action.take().unwrap();
            self.node = ROOT;
            self.pending_buf.clear();
            emit(InputEvent::Execute(a));
        }
    }

    #[inline]
    fn restart_from_root<E: FnMut(InputEvent)>(&mut self, byte: u8, emit: &mut E) {
        let next = self.root_next[byte as usize];
        if next == NONE {
            emit(InputEvent::PassThrough(byte));
        } else {
            self.pending_buf.clear();
            self.pending_buf.push(byte);
            self.descend(next, emit);
        }
    }

    /// Feed one stdin byte; emits events through `emit`. Returns nothing:
    /// dead-end prefix flushes can legitimately produce several `PassThrough`
    /// events for a single input byte, so a callback beats an Option here.
    pub fn process_byte<E: FnMut(InputEvent)>(&mut self, byte: u8, mut emit: E) {
        if self.node == ROOT {
            let next = self.root_next[byte as usize];
            if next == NONE {
                // Hot path: normal typing, bare arrows, everything not bound.
                emit(InputEvent::PassThrough(byte));
                return;
            }
            self.pending_buf.clear();
            self.pending_buf.push(byte);
            self.descend(next, &mut emit);
            return;
        }

        match self.find_child(self.node, byte) {
            Some(next) => {
                self.pending_buf.push(byte);
                self.descend(next, &mut emit);
            }
            None => {
                // Dead end: this byte does not continue the partial sequence.
                if let Some(a) = self.pending_action.take() {
                    // Longest match wins: complete it, then re-process this byte fresh.
                    self.pending_buf.clear();
                    self.node = ROOT;
                    emit(InputEvent::Execute(a));
                    self.restart_from_root(byte, &mut emit);
                } else {
                    // No completed action. Decide whether the abandoned partial
                    // belongs to the child app or to the multiplexer:
                    //   - Sequences started with a reserved control prefix byte
                    //     (< 0x20 and not ESC, i.e. C-b / C-s) are multiplexer
                    //     chords: the prefix is never child data, so swallow the
                    //     whole partial AND the failing byte (tmux `send-prefix`
                    //     semantics; a mistyped C-b Q must not inject junk).
                    //   - Sequences started with ESC or a printable byte belong to
                    //     the app (e.g. a user Alt-up binding is a prefix of plain
                    //     arrows): replay them so no key is lost, then restart.
                    let flush = std::mem::take(&mut self.pending_buf);
                    self.node = ROOT;
                    let app_owned = matches!(flush.first(), Some(&b) if b == 0x1b || b >= 0x20);
                    if app_owned {
                        for x in flush {
                            emit(InputEvent::PassThrough(x));
                        }
                        self.restart_from_root(byte, &mut emit);
                    }
                    // else: multiplexer prefix partial (C-b / C-s chord that went
                    // nowhere) — suppressed entirely, never leaks to the child.
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Key token expansion ("C-b S-Up" -> wire bytes)
// ---------------------------------------------------------------------------

/// Expand a whitespace-separated key spec into every wire byte sequence it may
/// arrive as. Plain arrows expand to both CSI and SS3 forms, so one binding
/// covers `DECCKM` on and off without duplicate config entries.
///
/// # Errors
/// Returns an error string if any key token is invalid or if `spec` expands to zero bytes.
pub fn expand_key_seq(spec: &str) -> Result<Vec<Vec<u8>>, String> {
    let mut forms: Vec<Vec<u8>> = vec![Vec::new()];
    for tok in spec.split_whitespace() {
        let token_forms = expand_key_token(tok)?;
        let mut next: Vec<Vec<u8>> = Vec::with_capacity(forms.len() * token_forms.len());
        for base in &forms {
            for f in &token_forms {
                let mut v = base.clone();
                v.extend_from_slice(f);
                next.push(v);
            }
        }
        forms = next;
    }
    forms.retain(|f| !f.is_empty());
    if forms.is_empty() {
        return Err(format!("empty key sequence: \"{spec}\""));
    }
    Ok(forms)
}

/// The wire form a named key takes: which CSI/SS3 terminator it uses, and
/// whether modifier bytes can be inserted at all.
enum Base {
    Letter(u8), // final byte of "\x1b[1;MA" style CSI / "\x1bOA"
    Tilde(u8),  // final byte of "\x1b[5;M~"
    Byte(u8),   // plain control byte, no modified form
}

fn named_key_base(name: &str) -> Option<Base> {
    Some(match name {
        "up" => Base::Letter(b'A'),
        "down" => Base::Letter(b'B'),
        "right" => Base::Letter(b'C'),
        "left" => Base::Letter(b'D'),
        "home" => Base::Letter(b'H'),
        "end" => Base::Letter(b'F'),
        "insert" => Base::Tilde(b'2'),
        "delete" | "del" => Base::Tilde(b'3'),
        "pgup" => Base::Tilde(b'5'),
        "pgdn" => Base::Tilde(b'6'),
        "enter" | "return" => Base::Byte(0x0d),
        "tab" => Base::Byte(0x09),
        "esc" => Base::Byte(0x1b),
        "space" => Base::Byte(0x20),
        "backspace" => Base::Byte(0x7f),
        _ => return None,
    })
}

fn encode_single_char_token(
    tok: &str,
    rest: &str,
    shift: bool,
    alt: bool,
    ctrl: bool,
) -> Result<Vec<Vec<u8>>, String> {
    let mut chars = rest.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return Err(format!("unknown key token: \"{tok}\""));
    };
    if !c.is_ascii() {
        return Err(format!("unknown key token: \"{tok}\""));
    }
    let mut b = c as u8;
    if ctrl {
        b = match b {
            b'a'..=b'z' | b'A'..=b'Z' => (b | 0x20) & 0x1f,
            b'[' => 0x1b,
            b'\\' => 0x1c,
            b']' => 0x1d,
            b'^' => 0x1e,
            b'_' => 0x1f,
            _ => return Err(format!("cannot combine Ctrl with '{c}'")),
        };
    } else if shift {
        if !b.is_ascii_alphabetic() {
            return Err(
                "Shift+char is layout-dependent; write the shifted glyph (e.g. \"+\") directly"
                    .to_string(),
            );
        }
        b = b.to_ascii_uppercase();
    }
    let mut wire = Vec::with_capacity(2);
    if alt {
        wire.push(0x1b);
    }
    wire.push(b);
    Ok(vec![wire])
}

fn expand_key_token(tok: &str) -> Result<Vec<Vec<u8>>, String> {
    let mut shift = false;
    let mut alt = false;
    let mut ctrl = false;
    let mut rest = tok;
    // Strip modifier prefixes in any order ("C-S-Up" == "S-C-Up").
    loop {
        let (r, m) = if rest.len() > 2 && rest[..2].eq_ignore_ascii_case("C-") {
            (&rest[2..], 1u8)
        } else if rest.len() > 2 && rest[..2].eq_ignore_ascii_case("S-") {
            (&rest[2..], 2u8)
        } else if rest.len() > 2 && rest[..2].eq_ignore_ascii_case("A-") {
            (&rest[2..], 4u8)
        } else {
            break;
        };
        match m {
            1 => ctrl = true,
            2 => shift = true,
            _ => alt = true,
        }
        rest = r;
    }

    let named = rest.to_ascii_lowercase();
    let Some(base) = named_key_base(&named) else {
        // Single character: preserve the ORIGINAL case (H vs h are distinct wires).
        return encode_single_char_token(tok, rest, shift, alt, ctrl);
    };

    // xterm modifier bits: shift=1, alt=2, ctrl=4; CSI param = 1 + bits.
    let mods = u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    match base {
        Base::Letter(final_byte) => {
            let mut out = Vec::new();
            if mods == 0 {
                out.push(vec![0x1b, b'[', final_byte]);
                out.push(vec![0x1b, b'O', final_byte]);
            } else {
                // xterm CSI: ESC [ 1 ; 1+mods <final>
                out.push(vec![0x1b, b'[', b'1', b';', b'1' + mods, final_byte]);
            }
            Ok(out)
        }
        Base::Tilde(num) => {
            let n = num - b'0';
            if mods == 0 {
                Ok(vec![vec![0x1b, b'[', n, b'~']])
            } else {
                Ok(vec![vec![0x1b, b'[', n, b';', b'1' + mods, b'~']])
            }
        }
        Base::Byte(b) => {
            let mut wire = Vec::with_capacity(2);
            if alt {
                wire.push(0x1b);
                wire.push(b);
                Ok(vec![wire])
            } else if mods != 0 {
                Err(format!("no wire form for modifiers on \"{tok}\""))
            } else {
                wire.push(b);
                Ok(vec![wire])
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Action names (TOML side)
// ---------------------------------------------------------------------------

#[must_use]
pub fn parse_action_name(name: &str) -> Option<Action> {
    Some(match name.trim().to_ascii_lowercase().as_str() {
        "split-vertical" => Action::SplitVertical,
        "split-horizontal" => Action::SplitHorizontal,
        "new-tab" => Action::NewTab,
        "close-tab" => Action::CloseTab,
        "close-pane" => Action::ClosePane,
        "force-close-pane" => Action::ForceClosePane,
        "next-tab" => Action::NextTab,
        "prev-tab" => Action::PrevTab,
        "focus-left" => Action::FocusPaneLeft,
        "focus-right" => Action::FocusPaneRight,
        "focus-up" => Action::FocusPaneUp,
        "focus-down" => Action::FocusPaneDown,
        "focus-next-pane" => Action::FocusNextPane,
        "resize-left" => Action::ResizePaneLeft,
        "resize-right" => Action::ResizePaneRight,
        "resize-up" => Action::ResizePaneUp,
        "resize-down" => Action::ResizePaneDown,
        "toggle-zoom" => Action::ToggleZoom,
        "copy-mode" => Action::EnterCopyMode,
        "paste-buffer" => Action::PasteBuffer,
        "rename-tab" => Action::RenameTab,
        "detach" => Action::Detach,
        "choose-tree" => Action::ChooseTree,
        "redraw" => Action::Redraw,
        "stash-pane" => Action::StashPane,
        "toggle-split" => Action::ToggleSplit,
        "swap-pane" => Action::SwapPane,
        n if n
            .strip_prefix("select-tab-")
            .is_some_and(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_digit()) =>
        {
            Action::SelectTab(n.as_bytes()[n.len() - 1] - b'0')
        }
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Built-in defaults + TOML config layering
// ---------------------------------------------------------------------------

/// The compiled-in default bindings — mirrors tmux conventions and reproduces
/// the pre-config behavior exactly (prefix C-b, secondary resize prefix C-s).
#[must_use]
pub fn default_bindings() -> Vec<(Vec<u8>, Action)> {
    let mut out: Vec<(Vec<u8>, Action)> = Vec::new();
    let mut add = |spec: &str, action: Action| {
        if let Ok(forms) = expand_key_seq(spec) {
            for f in forms {
                out.push((f, action));
            }
        }
    };

    // Splits
    add("C-b %", Action::SplitVertical);
    add("C-b |", Action::SplitVertical);
    add("C-b \\", Action::SplitVertical);
    add("C-b \"", Action::SplitHorizontal);
    add("C-b -", Action::SplitHorizontal);

    // Pane management
    add("C-b x", Action::ForceClosePane);
    add("C-b X", Action::ClosePane);
    add("C-b z", Action::ToggleZoom);
    add("C-b s", Action::StashPane);
    add("C-b S", Action::StashPane);
    add("C-b Space", Action::ToggleSplit);
    add("C-b {", Action::SwapPane);
    add("C-b }", Action::SwapPane);

    // Focus
    add("C-b o", Action::FocusNextPane);
    add("C-b h", Action::FocusPaneLeft);
    add("C-b l", Action::FocusPaneRight);
    add("C-b k", Action::FocusPaneUp);
    add("C-b j", Action::FocusPaneDown);

    // Resize (letter forms + tmux punctuation)
    add("C-b H", Action::ResizePaneLeft);
    add("C-b L", Action::ResizePaneRight);
    add("C-b K", Action::ResizePaneUp);
    add("C-b J", Action::ResizePaneDown);
    add("C-b <", Action::ResizePaneLeft);
    add("C-b >", Action::ResizePaneRight);
    add("C-b +", Action::ResizePaneDown);

    // Tabs & tree
    add("C-b c", Action::NewTab);
    add("C-b &", Action::CloseTab);
    add("C-b n", Action::NextTab);
    add("C-b p", Action::PrevTab);
    add("C-b w", Action::ChooseTree);
    add("C-b W", Action::ChooseTree);
    add("C-b r", Action::RenameTab);
    add("C-b R", Action::RenameTab);
    add("C-b ,", Action::RenameTab);
    for i in 0..=9u8 {
        add(&format!("C-b {i}"), Action::SelectTab(i));
    }

    // Copy mode
    add("C-b [", Action::EnterCopyMode);
    add("C-b ]", Action::PasteBuffer);
    add("C-b d", Action::Detach);

    // Double-prefix literal escapes: send real C-b / C-s to the child app.
    add("C-b C-b", Action::SendLiteral(0x02));
    add("C-s C-s", Action::SendLiteral(0x13));

    // Arrows after C-b: plain & Ctrl navigate; Shift/Alt/Shift+Alt/Shift+Ctrl resize.
    let arrows = [
        ("Up", Action::FocusPaneUp, Action::ResizePaneUp),
        ("Down", Action::FocusPaneDown, Action::ResizePaneDown),
        ("Right", Action::FocusPaneRight, Action::ResizePaneRight),
        ("Left", Action::FocusPaneLeft, Action::ResizePaneLeft),
    ];
    for (name, nav, resize) in arrows {
        add(&format!("C-b {name}"), nav);
        add(&format!("C-b C-{name}"), nav);
        add(&format!("C-b S-{name}"), resize);
        add(&format!("C-b A-{name}"), resize);
        add(&format!("C-b A-S-{name}"), resize);
        add(&format!("C-b C-S-{name}"), resize);
        // Secondary prefix: every arrow form resizes, no shift gymnastics.
        add(&format!("C-s {name}"), resize);
        add(&format!("C-s S-{name}"), resize);
        add(&format!("C-s A-{name}"), resize);
        add(&format!("C-s C-{name}"), resize);
        add(&format!("C-s A-S-{name}"), resize);
        add(&format!("C-s C-S-{name}"), resize);
    }

    out
}

// ---------------------------------------------------------------------------
// TOML config
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize, Default)]
pub struct SettingsFile {
    #[serde(default, rename = "resize-step")]
    pub resize_step: Option<u16>,
    #[serde(default)]
    pub unbind: Vec<String>,
}

#[derive(serde::Deserialize, Default)]
pub struct KeybindsFile {
    #[serde(default)]
    pub settings: SettingsFile,
    #[serde(default)]
    pub performance: crate::ui::scheduler::PerformanceConfig,
    /// sequence spec -> action name, e.g. "C-s Up" = "resize-up"
    #[serde(default)]
    pub keys: BTreeMap<String, String>,
}

impl Default for KeyEngine {
    fn default() -> Self {
        Self::build(std::iter::empty(), 5)
    }
}

impl KeyEngine {
    /// Path to the user config, if determinable.
    pub fn config_path() -> Option<std::path::PathBuf> {
        let dir = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|d| !d.is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config"))
            })?;
        Some(dir.join("smux").join("keybinds.toml"))
    }

    /// Defaults layered with the user config file. A missing file is not an
    /// error; per-entry problems are returned as warnings (startup continues).
    #[must_use]
    pub fn load() -> (Self, Vec<String>) {
        let path = Self::config_path();
        let text = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
        match text {
            Some(t) => Self::build_from_config_text(&t),
            None => (Self::build(default_bindings(), 5), Vec::new()),
        }
    }

    #[must_use]
    pub fn build_from_config_text(text: &str) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let file: KeybindsFile = match toml::from_str(text) {
            Ok(f) => f,
            Err(e) => {
                warnings.push(format!("invalid TOML, falling back to defaults: {e}"));
                return (Self::build(default_bindings(), 5), warnings);
            }
        };

        let resize_step = file.settings.resize_step.unwrap_or(5).clamp(1, 100);
        let mut map: BTreeMap<Vec<u8>, Action> = default_bindings().into_iter().collect();

        for spec in &file.settings.unbind {
            match expand_key_seq(spec) {
                Ok(forms) => {
                    for f in forms {
                        if map.remove(&f).is_none() {
                            warnings.push(format!("unbind: no binding for \"{spec}\""));
                        }
                    }
                }
                Err(e) => warnings.push(format!("unbind: {e}")),
            }
        }

        for (spec, action_name) in &file.keys {
            let Some(action) = parse_action_name(action_name) else {
                warnings.push(format!(
                    "keys: unknown action \"{action_name}\" for \"{spec}\""
                ));
                continue;
            };
            match expand_key_seq(spec) {
                Ok(forms) => {
                    for f in forms {
                        map.insert(f, action);
                    }
                }
                Err(e) => warnings.push(format!("keys: {e}")),
            }
        }

        let mut engine = Self::build(map, resize_step);
        engine.performance = file.performance.clamped();
        (engine, warnings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive(engine: &mut KeyEngine, bytes: &[u8]) -> Vec<InputEvent> {
        let mut out = Vec::new();
        for &b in bytes {
            engine.process_byte(b, |ev| out.push(ev));
        }
        out
    }

    fn default_engine() -> KeyEngine {
        KeyEngine::build(default_bindings(), 5)
    }

    #[test]
    fn test_hot_path_passthrough() {
        let mut e = default_engine();
        // Normal typing: every byte passes through untouched, engine stays idle.
        assert_eq!(
            drive(&mut e, b"ls -la\r"),
            vec![
                InputEvent::PassThrough(b'l'),
                InputEvent::PassThrough(b's'),
                InputEvent::PassThrough(b' '),
                InputEvent::PassThrough(b'-'),
                InputEvent::PassThrough(b'l'),
                InputEvent::PassThrough(b'a'),
                InputEvent::PassThrough(0x0d),
            ]
        );
        // Bare arrows (no prefix) belong to the child app, not the engine.
        assert!(e.is_idle());
        assert_eq!(
            drive(&mut e, b"\x1b[A"),
            vec![
                InputEvent::PassThrough(0x1b),
                InputEvent::PassThrough(b'['),
                InputEvent::PassThrough(b'A'),
            ]
        );
        assert!(e.is_idle());
    }

    #[test]
    fn test_prefix_char_bindings() {
        let mut e = default_engine();
        assert_eq!(
            drive(&mut e, b"\x02%"),
            vec![InputEvent::Execute(Action::SplitVertical)]
        );
        assert_eq!(
            drive(&mut e, b"\x02H"),
            vec![InputEvent::Execute(Action::ResizePaneLeft)]
        );
        assert_eq!(
            drive(&mut e, b"\x02,"),
            vec![InputEvent::Execute(Action::RenameTab)]
        );
        assert_eq!(
            drive(&mut e, b"\x020"),
            vec![InputEvent::Execute(Action::SelectTab(0))]
        );
    }

    #[test]
    fn test_arrow_bindings() {
        let mut e = default_engine();
        // C-b + plain CSI arrow -> navigate
        assert_eq!(
            drive(&mut e, b"\x02\x1b[A"),
            vec![InputEvent::Execute(Action::FocusPaneUp)]
        );
        // C-b + plain SS3 arrow -> navigate (DECCKM form)
        assert_eq!(
            drive(&mut e, b"\x02\x1bOD"),
            vec![InputEvent::Execute(Action::FocusPaneLeft)]
        );
        // C-b + Ctrl+arrow -> navigate
        assert_eq!(
            drive(&mut e, b"\x02\x1b[1;5C"),
            vec![InputEvent::Execute(Action::FocusPaneRight)]
        );
        // C-b + Shift+arrow -> resize
        assert_eq!(
            drive(&mut e, b"\x02\x1b[1;2A"),
            vec![InputEvent::Execute(Action::ResizePaneUp)]
        );
        // C-s + plain arrow -> resize (secondary prefix)
        assert_eq!(
            drive(&mut e, b"\x13\x1b[D"),
            vec![InputEvent::Execute(Action::ResizePaneLeft)]
        );
        assert_eq!(
            drive(&mut e, b"\x13\x1b[1;3C"),
            vec![InputEvent::Execute(Action::ResizePaneRight)]
        );
        // Same packet, prefix and arrow in one read
        assert_eq!(
            drive(&mut e, b"\x02\x1b[B"),
            vec![InputEvent::Execute(Action::FocusPaneDown)]
        );
        assert!(e.is_idle());
    }

    #[test]
    fn test_double_prefix_literal() {
        let mut e = default_engine();
        assert_eq!(
            drive(&mut e, b"\x02\x02"),
            vec![InputEvent::Execute(Action::SendLiteral(0x02))]
        );
        assert_eq!(
            drive(&mut e, b"\x13\x13"),
            vec![InputEvent::Execute(Action::SendLiteral(0x13))]
        );
    }

    #[test]
    fn test_dead_end_prefix_is_suppressed() {
        let mut e = default_engine();
        // C-b then an unbound byte: the whole chord is suppressed (tmux-style) —
        // a mistyped prefix must never inject 0x02 or the stray key into the child.
        assert_eq!(drive(&mut e, b"\x02\x01"), vec![]);
        assert_eq!(drive(&mut e, b"\x02Q"), vec![]);
        assert!(e.is_idle());
        // ...but a mistyped C-s followed by a printable key is equally inert.
        assert_eq!(drive(&mut e, b"\x13z"), vec![]);
    }

    #[test]
    fn test_longest_match_wins() {
        let binds = vec![
            (vec![0x02], Action::Redraw),
            (vec![0x02, b'x'], Action::ForceClosePane),
        ];
        let mut e = KeyEngine::build(binds, 5);
        // C-b x completes the longer binding, not the C-b action.
        assert_eq!(
            drive(&mut e, b"\x02x"),
            vec![InputEvent::Execute(Action::ForceClosePane)]
        );
        // C-b then dead byte: longest completed action (Redraw) runs, the
        // stray byte restarts from root and passes through.
        assert_eq!(
            drive(&mut e, b"\x02q"),
            vec![
                InputEvent::Execute(Action::Redraw),
                InputEvent::PassThrough(b'q'),
            ]
        );
    }

    #[test]
    fn test_esc_root_binding_replays_on_mismatch() {
        // User binds Alt+Up ("A-Up") at root -> 0x1b becomes a root byte.
        let binds = vec![(
            vec![0x1b, b'[', b'1', b';', b'3', b'A'],
            Action::FocusPaneUp,
        )];
        let mut e = KeyEngine::build(binds, 5);
        // A plain Up ("\x1b[A") must NOT corrupt: partial "\x1b[" flushes, 'A' follows.
        assert_eq!(
            drive(&mut e, b"\x1b[A"),
            vec![
                InputEvent::PassThrough(0x1b),
                InputEvent::PassThrough(b'['),
                InputEvent::PassThrough(b'A'),
            ]
        );
        assert!(e.is_idle());
        // The actual bound form works.
        assert_eq!(
            drive(&mut e, b"\x1b[1;3A"),
            vec![InputEvent::Execute(Action::FocusPaneUp)]
        );
    }

    #[test]
    fn test_token_expansion() {
        assert_eq!(expand_key_seq("C-b").unwrap(), vec![vec![0x02]]);
        assert_eq!(
            expand_key_seq("C-b C-Left").unwrap(),
            vec![vec![0x02, 0x1b, b'[', b'1', b';', b'5', b'D']]
        );
        // Plain arrows expand to CSI + SS3
        assert_eq!(
            expand_key_seq("Up").unwrap(),
            vec![vec![0x1b, b'[', b'A'], vec![0x1b, b'O', b'A']]
        );
        // Modifier param = 1 + bits (shift=1, alt=2, ctrl=4)
        assert_eq!(
            expand_key_seq("S-A-Up").unwrap(),
            vec![vec![0x1b, b'[', b'1', b';', b'4', b'A']]
        );
        assert_eq!(expand_key_seq("A-x").unwrap(), vec![vec![0x1b, b'x']]);
        assert_eq!(expand_key_seq("C-b C-b").unwrap(), vec![vec![0x02, 0x02]]);
        assert!(expand_key_seq("C-b Bogus12").is_err());
        assert!(expand_key_seq("").is_err());
        assert!(expand_key_seq("S-+").is_err()); // layout-dependent -> rejected
    }

    #[test]
    fn test_case_sensitive_char_tokens() {
        // Named keys match case-insensitively; single characters must not lose case.
        assert_eq!(expand_key_seq("C-b H").unwrap(), vec![vec![0x02, b'H']]);
        assert_eq!(expand_key_seq("C-b h").unwrap(), vec![vec![0x02, b'h']]);
        let mut e = default_engine();
        assert_eq!(
            drive(&mut e, b"\x02h"),
            vec![InputEvent::Execute(Action::FocusPaneLeft)]
        );
        assert_eq!(
            drive(&mut e, b"\x02H"),
            vec![InputEvent::Execute(Action::ResizePaneLeft)]
        );
        assert_eq!(
            drive(&mut e, b"\x02x"),
            vec![InputEvent::Execute(Action::ForceClosePane)]
        );
        assert_eq!(
            drive(&mut e, b"\x02X"),
            vec![InputEvent::Execute(Action::ClosePane)]
        );
    }

    #[test]
    fn test_action_names() {
        assert_eq!(
            parse_action_name("resize-left"),
            Some(Action::ResizePaneLeft)
        );
        assert_eq!(
            parse_action_name("Select-Tab-3"),
            Some(Action::SelectTab(3))
        );
        assert_eq!(parse_action_name("send-prefix"), None);
        assert_eq!(parse_action_name("choose-tree"), Some(Action::ChooseTree));
    }

    #[test]
    fn test_config_layering() {
        let text = r#"
[settings]
resize-step = 9
unbind = ["C-b +"]

[keys]
"C-b q" = "detach"
"C-b C-Up" = "resize-up"
"#;
        let (mut e, warnings) = KeyEngine::build_from_config_text(text);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(e.resize_step, 9);
        // Unbound key: chord fully suppressed (prefix never reaches the child).
        assert_eq!(drive(&mut e, b"\x02+"), vec![]);
        // New binding works.
        assert_eq!(
            drive(&mut e, b"\x02q"),
            vec![InputEvent::Execute(Action::Detach)]
        );
        // Override: C-b Ctrl+Up was navigate by default, config makes it resize.
        assert_eq!(
            drive(&mut e, b"\x02\x1b[1;5A"),
            vec![InputEvent::Execute(Action::ResizePaneUp)]
        );
    }

    #[test]
    fn test_bad_config_warns_and_keeps_defaults() {
        let (mut e, warnings) = KeyEngine::build_from_config_text(
            "[keys]\n\"C-b zzz\" = \"detach\"\n\"C-b q\" = \"no-such-action\"\n",
        );
        assert_eq!(warnings.len(), 2); // bad key token + bad action name
        // Defaults still intact.
        assert_eq!(
            drive(&mut e, b"\x02z"),
            vec![InputEvent::Execute(Action::ToggleZoom)]
        );
    }

    #[test]
    fn test_performance_config_layering_and_clamping() {
        let text = r"
[performance]
batch-debounce-ms = 4
fast-path-min-ms = 0
max-pty-reads-per-tick = 128
batch-drain-iters = 0
";
        let (e, warnings) = KeyEngine::build_from_config_text(text);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(e.performance.batch_debounce_ms, 4);
        assert_eq!(e.performance.fast_path_min_ms, 0);
        assert_eq!(e.performance.max_pty_reads_per_tick, 64); // clamped
        assert_eq!(e.performance.batch_drain_iters, 1); // clamped
    }
}
