# Document 34: UI Component Decomposition — TabBar and Border Hit-Testing

> **Focus**: Decoupling UI widget logic from the root `Session` struct. Introducing independent `TabBar` and `BorderLayout` components that return typed user intents (`TabBarAction`, `BorderAction`) rather than mutating global session state directly.

---

## 1. The "God-Object" Anti-Pattern in Multiplexers

In traditional multiplexer codebases (like early `tmux` or naive Rust prototypes), the top-level session struct tends to accumulate unrelated UI responsibilities:
- Managing PTY master file descriptors.
- Parsing ANSI escape sequences.
- Traversal of split trees.
- **AND** calculating tab bar character offsets `[start_col..end_col]`.
- **AND** rendering corner box glyphs.
- **AND** mouse hit-testing.

This violates the Single Responsibility Principle and causes borrow-checker headaches:
- If `Session::handle_tab_click` mutates `self.tabs` and `self.active_tab_idx` directly inside a nested mouse-parsing loop, the Rust borrow checker blocks concurrent access to other session fields.
- The tab bar cannot be tested in isolation without spinning up an entire `Session` with mock PTYs and OS handles.
- Supporting top vs bottom tab bars, or hiding the tab bar when only 1 tab exists, requires scattering `if` checks across the entire session.

---

## 2. The Solution: Decoupled UI Components

Instead of `Session` owning the hit-testing math, we decompose the UI into dedicated components that take screen coordinates and return **typed user intents**:

```
[Raw Mouse Event on Host Stdin]
              │
              ▼
┌──────────────────────────────────────────────┐
│                  SESSION                     │
│  (Coordinates & Routes Events)               │
└───────┬──────────────────────────────┬───────┘
        │ if row == tab_bar.row        │ if hits split border
        ▼                              ▼
┌──────────────────────────────┐┌──────────────────────────────┐
│           TAB BAR            ││        BORDER LAYOUT         │
│  (Pure UI Component)         ││  (Pure UI Component)         │
│                              ││                              │
│  tab_bar.handle_click(col)   ││  layout.hit_test(col, row)   │
└──────────────┬───────────────┘└──────────────┬───────────────┘
               │                              │
               ▼ returns intent               ▼ returns intent
┌──────────────────────────────┐┌──────────────────────────────┐
│        TabBarAction          ││         BorderAction         │
│  • SelectTab(usize)          ││  • StartDrag(SplitId, Axis)  │
│  • CloseTab(usize)           ││  • None                      │
│  • NewTab                    ││                              │
└──────────────┬───────────────┘└──────────────┬───────────────┘
               │                              │
               └──────────────┬───────────────┘
                              │
                              ▼ Session executes intent
               ┌──────────────────────────────┐
               │    Session State Mutation    │
               │  • session.switch_tab(idx)   │
               │  • session.create_tab()      │
               │  • session.begin_drag(...)   │
               └──────────────────────────────┘
```

---

## 3. Dedicated `TabBar` Component

`TabBar` is an independent, testable struct that knows nothing about PTYs, child processes, or operating system handles.

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabBarPosition {
    Top,    // Row 0
    Bottom, // Row screen_rows - 1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabBarAction {
    SelectTab(usize),
    CloseTab(usize),
    NewTab,
}

#[derive(Debug, Clone)]
pub struct TabItem {
    pub id: u32,
    pub title: String,
    pub start_col: u16, // inclusive
    pub end_col: u16,   // exclusive
    pub close_btn_col: Option<u16>,
}

#[derive(Debug, Clone)]
pub struct TabBar {
    pub position: TabBarPosition,
    pub items: Vec<TabItem>,
    pub new_tab_btn_start: u16,
    pub new_tab_btn_end: u16,
    pub is_visible: bool,
}

impl TabBar {
    pub fn new(position: TabBarPosition) -> Self {
        Self {
            position,
            items: Vec::new(),
            new_tab_btn_start: 0,
            new_tab_btn_end: 0,
            is_visible: true,
        }
    }

    /// Recompute layout coordinates of tab headers across the given screen width
    pub fn layout(&mut self, tabs: &[Tab], active_idx: usize, total_cols: u16) {
        self.items.clear();
        let mut col = 0;

        for (idx, tab) in tabs.iter().enumerate() {
            let start_col = col;
            // Title format: " [1: Title] " or " 1: Title × "
            let title_len = tab.title.len() as u16 + 5; // e.g. " 1: Main "
            let end_col = (start_col + title_len).min(total_cols);

            let close_btn_col = if idx == active_idx && end_col > start_col + 2 {
                Some(end_col - 2) // Clickable '×' before trailing space
            } else {
                None
            };

            self.items.push(TabItem {
                id: tab.id,
                title: tab.title.clone(),
                start_col,
                end_col,
                close_btn_col,
            });

            col = end_col + 1; // 1-column separator gap
            if col >= total_cols {
                break;
            }
        }

        // Place [+] new tab button
        if col + 3 <= total_cols {
            self.new_tab_btn_start = col;
            self.new_tab_btn_end = col + 3; // " + "
        }
    }

    /// Pure Hit-Testing: maps a column click to a high-level intent.
    /// Does NOT mutate session or PTYs!
    pub fn handle_click(&self, col: u16) -> Option<TabBarAction> {
        // 1. Check tab headers
        for (idx, item) in self.items.iter().enumerate() {
            if col >= item.start_col && col < item.end_col {
                if let Some(close_col) = item.close_btn_col {
                    if col == close_col {
                        return Some(TabBarAction::CloseTab(idx));
                    }
                }
                return Some(TabBarAction::SelectTab(idx));
            }
        }

        // 2. Check [+] button
        if col >= self.new_tab_btn_start && col < self.new_tab_btn_end {
            return Some(TabBarAction::NewTab);
        }

        None
    }

    /// Returns the host row index where the tab bar is located
    #[inline(always)]
    pub fn row(&self, screen_rows: u16) -> u16 {
        match self.position {
            TabBarPosition::Top => 0,
            TabBarPosition::Bottom => screen_rows.saturating_sub(1),
        }
    }
}
```

---

## 4. How `Session` Coordinates Cleanly

Because `TabBar::handle_click` is a pure query returning `Option<TabBarAction>`, `Session`'s event handler is reduced to a clean 6-line match block:

```rust
impl Session {
    pub fn handle_mouse_click(&mut self, col: u16, row: u16) -> io::Result<()> {
        let tab_row = self.tab_bar.row(self.screen_rows);

        // 1. Route to TabBar if click is on the tab bar row
        if self.tab_bar.is_visible && row == tab_row {
            if let Some(action) = self.tab_bar.handle_click(col) {
                match action {
                    TabBarAction::SelectTab(idx) => self.switch_active_tab(idx)?,
                    TabBarAction::CloseTab(idx) => self.close_tab(idx)?,
                    TabBarAction::NewTab => self.create_new_tab("Shell".to_string())?,
                }
            }
            return Ok(());
        }

        // 2. Route to split border hit-tester
        if let Some(border_hit) = self.hit_test_border(col, row) {
            self.begin_border_drag(border_hit);
            return Ok(());
        }

        // 3. Route to active pane interior
        self.route_click_to_pane(col, row)?;
        Ok(())
    }
}
```

---

## 5. Architectural Benefits of Decoupling

| Aspect | `Session`-Owned Approach | Decoupled `TabBar` Component |
| :--- | :--- | :--- |
| **Testing** | Requires full `Session` + mock PTYs + pipes | Can unit test tab clicks, wrap math, and layout with **0 dependencies** |
| **Configurability** | Hardcoded to row 0 | Toggle `Top` vs `Bottom` or `hide_when_single_tab` instantly |
| **Borrow Checker** | Contends over `&mut Session` during layout | Pure borrows: `tab_bar.layout(&tabs, active_idx, cols)` |
| **Code Modularity** | Bloats `Session` into a 2,000-line monolith | Isolated, focused struct ($< 100\text{ LOC}$) |
| **Separation of Concerns**| Mixing OS PTY orchestration with text layout | Clear boundary: UI calculates intents, Session executes state changes |
