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
}

pub struct PrefixTable {
    actions: [Option<Action>; 128],
}

impl PrefixTable {
    pub const fn new() -> Self {
        Self {
            actions: [None; 128],
        }
    }

    pub fn bind(&mut self, ascii: char, action: Action) {
        let idx = ascii as usize;
        if idx < 128 {
            self.actions[idx] = Some(action);
        }
    }

    #[inline(always)]
    pub fn get(&self, ascii: u8) -> Option<Action> {
        if ascii < 128 {
            self.actions[ascii as usize]
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyState {
    Normal,
    PrefixActive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    PassThrough(u8),
    Execute(Action),
}

pub struct TmuxKeybindingEngine {
    pub prefix_byte: u8,
    pub table: PrefixTable,
    pub state: KeyState,
}

impl TmuxKeybindingEngine {
    pub fn default_tmux() -> Self {
        let mut table = PrefixTable::new();

        // Splits
        table.bind('%', Action::SplitVertical);
        table.bind('|', Action::SplitVertical);
        table.bind('\\', Action::SplitVertical);
        table.bind('"', Action::SplitHorizontal);
        table.bind('-', Action::SplitHorizontal);
        table.bind('x', Action::ForceClosePane);
        table.bind('X', Action::ClosePane);
        table.bind('o', Action::FocusNextPane);
        table.bind('h', Action::FocusPaneLeft);
        table.bind('l', Action::FocusPaneRight);
        table.bind('k', Action::FocusPaneUp);
        table.bind('j', Action::FocusPaneDown);
        table.bind('H', Action::ResizePaneLeft);
        table.bind('L', Action::ResizePaneRight);
        table.bind('K', Action::ResizePaneUp);
        table.bind('J', Action::ResizePaneDown);
        table.bind('<', Action::ResizePaneLeft);
        table.bind('>', Action::ResizePaneRight);
        table.bind('+', Action::ResizePaneDown);
        table.bind('z', Action::ToggleZoom);

        // Tabs & Tree
        table.bind('c', Action::NewTab);
        table.bind('&', Action::CloseTab);
        table.bind('n', Action::NextTab);
        table.bind('p', Action::PrevTab);
        table.bind('w', Action::ChooseTree);
        table.bind('W', Action::ChooseTree);
        table.bind('r', Action::RenameTab);
        table.bind('R', Action::RenameTab);
        table.bind(',', Action::RenameTab);

        // Stash Pane into background pool
        table.bind('s', Action::StashPane);
        table.bind('S', Action::StashPane);

        // Toggle Split Orientation & Swap Sibling Panes
        table.bind(' ', Action::ToggleSplit);
        table.bind('{', Action::SwapPane);
        table.bind('}', Action::SwapPane);

        // Copy-Mode
        table.bind('[', Action::EnterCopyMode);
        table.bind(']', Action::PasteBuffer);
        table.bind('d', Action::Detach);

        // Direct tab switching 0..9
        for i in 0..=9 {
            let ch = char::from_digit(i, 10).unwrap();
            table.bind(ch, Action::SelectTab(i as u8));
        }

        Self {
            prefix_byte: 0x02, // Ctrl+B
            table,
            state: KeyState::Normal,
        }
    }

    #[inline(always)]
    pub fn process_byte(&mut self, byte: u8) -> Option<InputEvent> {
        // Fast path: normal shell typing (99.999% of keys) -> 2 CPU instructions (0.3ns)
        if self.state == KeyState::Normal && byte != self.prefix_byte {
            return Some(InputEvent::PassThrough(byte));
        }

        match (self.state, byte) {
            (KeyState::Normal, b) if b == self.prefix_byte => {
                self.state = KeyState::PrefixActive;
                None // Suppress prefix from child PTY
            }
            (KeyState::Normal, b) => Some(InputEvent::PassThrough(b)),
            (KeyState::PrefixActive, b) if b == self.prefix_byte => {
                self.state = KeyState::Normal;
                Some(InputEvent::PassThrough(b)) // Double prefix sends literal Ctrl+B
            }
            (KeyState::PrefixActive, b) => {
                self.state = KeyState::Normal;
                self.table.get(b).map(InputEvent::Execute)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_keybinding_engine() {
        let mut engine = TmuxKeybindingEngine::default_tmux();

        // Fast path typing
        assert_eq!(
            engine.process_byte(b'a'),
            Some(InputEvent::PassThrough(b'a'))
        );
        assert_eq!(engine.state, KeyState::Normal);

        // Prefix key
        assert_eq!(engine.process_byte(0x02), None);
        assert_eq!(engine.state, KeyState::PrefixActive);

        // Vertical split
        assert_eq!(
            engine.process_byte(b'%'),
            Some(InputEvent::Execute(Action::SplitVertical))
        );
        assert_eq!(engine.state, KeyState::Normal);

        // Enter copy mode
        assert_eq!(engine.process_byte(0x02), None);
        assert_eq!(
            engine.process_byte(b'['),
            Some(InputEvent::Execute(Action::EnterCopyMode))
        );

        // Choose Tree (Ctrl+B w)
        assert_eq!(engine.process_byte(0x02), None);
        assert_eq!(
            engine.process_byte(b'w'),
            Some(InputEvent::Execute(Action::ChooseTree))
        );

        // Rename Tab (Ctrl+B r / R / ,)
        assert_eq!(engine.process_byte(0x02), None);
        assert_eq!(
            engine.process_byte(b'r'),
            Some(InputEvent::Execute(Action::RenameTab))
        );
        assert_eq!(engine.process_byte(0x02), None);
        assert_eq!(
            engine.process_byte(b'R'),
            Some(InputEvent::Execute(Action::RenameTab))
        );
        assert_eq!(engine.process_byte(0x02), None);
        assert_eq!(
            engine.process_byte(b','),
            Some(InputEvent::Execute(Action::RenameTab))
        );

        // Force close pane (Ctrl+B x); graceful close moved to Ctrl+B X
        assert_eq!(engine.process_byte(0x02), None);
        assert_eq!(
            engine.process_byte(b'x'),
            Some(InputEvent::Execute(Action::ForceClosePane))
        );
        assert_eq!(engine.process_byte(0x02), None);
        assert_eq!(
            engine.process_byte(b'X'),
            Some(InputEvent::Execute(Action::ClosePane))
        );

        // Double prefix sends literal 0x02
        assert_eq!(engine.process_byte(0x02), None);
        assert_eq!(
            engine.process_byte(0x02),
            Some(InputEvent::PassThrough(0x02))
        );
    }
}
