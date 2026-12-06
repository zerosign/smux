use crate::bsp::{GridSize, Rect};
use crate::cell::{TerminalCell, text_cells};
use crate::geom::{ColSpan, Edge, RowFlow, ScreenLayout};
use crate::osc_7501::Attention;
use crate::compositor::{Compositor, RowCursor, Widget};
use crate::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabBarPosition {
    Top,
    Bottom,
}

impl TabBarPosition {
    #[inline(always)]
    pub const fn edge(self) -> Edge {
        match self {
            TabBarPosition::Top => Edge::Top,
            TabBarPosition::Bottom => Edge::Bottom,
        }
    }

    /// The screen split into this bar's chrome row and the pane content
    /// area. The bar's own view and every pane layout derive from the same
    /// `ScreenLayout`, so "which row is the bar's" has exactly one answer.
    #[inline]
    pub fn layout(self, screen: GridSize) -> ScreenLayout {
        let screen = Rect::new(0, 0, screen.width as u16, screen.height as u16);
        ScreenLayout::with_chrome(screen, self.edge(), 1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabBarAction {
    SelectTab(usize),
    CloseTab(usize),
    NewTab,
}

#[derive(Debug, Clone)]
pub struct TabItem {
    pub tab_idx: usize,
    pub title: String,
    /// Attention badge glyph (docs/62 §2.2): bell ●, 7501 ⚠/✗/✓/⏳.
    pub badge: Option<char>,
    pub start_col: u16,
    pub end_col: u16,
}

/// Tab bar with FULL ownership of its redraw economics (docs/65): the
/// dirty flag, the attention-badge diff, and the overlay-presence latch
/// all lived as three loose fields on Session; one feature, one owner.
#[derive(Debug, Clone)]
pub struct TabBar {
    pub position: TabBarPosition,
    pub items: Vec<TabItem>,
    pub active_idx: usize,
    pub bounds: Rect,
    dirty: bool,
    had_overlay: bool,
    prev_attention: Vec<Option<Attention>>,
}

impl TabBar {
    pub fn new(position: TabBarPosition) -> Self {
        Self {
            position,
            items: Vec::new(),
            active_idx: 0,
            bounds: Rect::new(0, 0, 0, 1),
            dirty: true,
            had_overlay: false,
            prev_attention: Vec::new(),
        }
    }

    /// Structural change (tab added/removed/renamed, focus, layout shift).
    #[inline]
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Current dirty state (observable by tests and Session logging).
    #[inline]
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Attention-diff latch (docs/62 §2.2): any badge change dirties the bar.
    /// The bar is ONE consumer of `attention::tab_attention`; IPC reads the
    /// same source directly, so badges and JSON can never disagree.
    pub fn note_attention(&mut self, attention: &[Option<Attention>]) {
        if attention != self.prev_attention.as_slice() {
            self.prev_attention = attention.to_vec();
            self.dirty = true;
        }
    }

    /// Full bar pass gated by the latches: relayout+draw when dirty, when an
    /// overlay is present (drawn every frame to stay live), or when an
    /// overlay just vanished (one final pass to erase it). Overlays paint
    /// over the bar row; their TEXT is caller-formatted, this is the surface.
    pub fn draw_if_needed(
        &mut self,
        tabs_meta: &[(u32, &str, Option<char>)],
        active_idx: usize,
        screen_cols: u16,
        search_prompt: Option<&str>,
        rename_prompt: Option<&str>,
        compositor: &mut Compositor,
        theme: &Theme,
    ) {
        let has_overlay = search_prompt.is_some() || rename_prompt.is_some();
        if !(self.dirty || has_overlay || self.had_overlay) {
            return;
        }
        self.layout_tabs(tabs_meta, active_idx, screen_cols);
        self.draw(compositor, theme);
        if has_overlay {
            let tab_row = self.bounds().y as usize;
            let cols = screen_cols as usize;
            let front_bar = compositor.front_row_mut(tab_row);
            if let Some(prompt) = search_prompt {
                RowCursor::new(front_bar, ColSpan::across(cols))
                    .write_str(prompt, 0xFFFF00FF, 0x00000000, false);
            }
            if let Some(input) = rename_prompt {
                let prompt = format!("(rename-tab) {}_", input);
                RowCursor::new(front_bar, ColSpan::across(cols)).write_str(&prompt, 0x50FA7BFF, 0x00000000, false);
            }
        }
        self.dirty = false;
        self.had_overlay = has_overlay;
    }

    #[inline(always)]
    pub fn row(&self, screen_rows: u16) -> u16 {
        self.position
            .layout(GridSize::new(1, screen_rows as usize))
            .chrome
            .y
    }

    fn format_tab_label(id: u32, title: &str) -> String {
        if title.is_empty() || title == id.to_string() {
            format!("#{}", id)
        } else if title.starts_with('#') {
            title.to_string()
        } else {
            format!("#{}:{}", id, title)
        }
    }

    pub fn layout_tabs(
        &mut self,
        tabs: &[(u32, &str, Option<char>)],
        active_idx: usize,
        screen_cols: u16,
    ) {
        const ACTIVE_PREFIX: &str = "● "; // width measured, never assumed
        const TAB_GAP_COLS: u16 = 2;
        const FALLBACK_START_COL: u16 = 2;

        self.items.clear();
        self.active_idx = active_idx;
        self.bounds.width = screen_cols;
        if tabs.is_empty() {
            return;
        }

        let labels: Vec<String> = tabs
            .iter()
            .map(|&(id, title, _)| Self::format_tab_label(id, title))
            .collect();

        let lengths: Vec<u16> = labels
            .iter()
            .enumerate()
            .map(|(idx, label)| {
                let extra = if idx == active_idx {
                    text_cells(ACTIVE_PREFIX)
                } else {
                    0
                };
                // " " + the actual glyph width (⚠ and ⏳ are not the same).
                let badge = tabs[idx]
                    .2
                    .map(|g| 1 + crate::cell::char_cells(g))
                    .unwrap_or(0);
                text_cells(label) + extra + badge
            })
            .map(|w| w as u16)
            .collect();

        // Shared row algebra (docs/65 Rule 6): total/center/place with
        // overflow come from geom::RowFlow — identical arithmetic to the
        // hand-rolled version it replaced, now reusable by any row of items.
        let widths: Vec<usize> = lengths.iter().map(|&w| w as usize).collect();
        let avail = screen_cols as usize;
        let total = RowFlow::total(&widths, TAB_GAP_COLS as usize);
        let start = RowFlow::centered_start(total, avail, FALLBACK_START_COL as usize);
        let mut flow = RowFlow::with_start(start, avail, TAB_GAP_COLS as usize);

        for (idx, label) in labels.into_iter().enumerate() {
            let Some(span) = flow.place(widths[idx]) else {
                break;
            };
            self.items.push(TabItem {
                tab_idx: idx,
                title: label,
                // Suppression of the watched pane's own signals happens at the
                // Session derivation; a hidden split in the ACTIVE tab still
                // earns its tab a badge (docs/62).
                badge: tabs.get(idx).and_then(|t| t.2),
                start_col: span.start as u16,
                end_col: span.end as u16,
            });
        }
    }

    pub fn handle_click(&self, col: u16) -> Option<TabBarAction> {
        for item in &self.items {
            if col >= item.start_col && col < item.end_col {
                return Some(TabBarAction::SelectTab(item.tab_idx));
            }
        }
        None
    }

    #[inline(always)]
    fn paint_badge(cursor: &mut RowCursor<'_>, item: &TabItem, theme: &Theme) {
        if let Some(glyph) = item.badge {
            cursor.write_str(" ", 0xFFFFFFFF, theme.tab_bar_bg, false);
            cursor.write_str(
                glyph.encode_utf8(&mut [0u8; 4]),
                theme.attention_badge,
                theme.tab_bar_bg,
                true,
            );
        }
    }
}

impl Widget for TabBar {
    #[inline(always)]
    fn bounds(&self) -> Rect {
        self.bounds
    }

    fn draw(&mut self, compositor: &mut Compositor, theme: &Theme) {
        let screen = compositor.size();
        let layout = self.position.layout(screen);
        self.bounds = layout.chrome;
        let tab_row = layout.chrome.y as usize;
        if tab_row >= screen.height || layout.chrome.width == 0 {
            return;
        }

        let front_bar = compositor.front_row_mut(tab_row);
        for cell in front_bar.iter_mut() {
            *cell = TerminalCell::new(' ', 0xFFFFFFFF, theme.tab_bar_bg);
        }

        for item in &self.items {
            let mut cursor = RowCursor::new(front_bar, ColSpan::new(item.start_col as usize, screen.width));
            let active = item.tab_idx == self.active_idx;
            let (fg, bold) = if active {
                (theme.tab_active_fg, true)
            } else {
                (theme.tab_inactive_fg, false)
            };
            if active {
                cursor.write_str("●", theme.tab_bullet, theme.tab_bar_bg, true);
                cursor.write_str(" ", 0xFFFFFFFF, theme.tab_bar_bg, false);
            }
            cursor.write_str(&item.title, fg, theme.tab_bar_bg, bold);
            Self::paint_badge(&mut cursor, item, theme);
        }
        compositor.damage.mark_row(tab_row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tabbar_hit_testing() {
        let mut bar = TabBar::new(TabBarPosition::Bottom);
        let tabs = [(1, "#1", None), (2, "#2", None)];
        bar.layout_tabs(&tabs, 0, 80);

        assert_eq!(bar.items[0].title, "#1");
        assert_eq!(bar.items[1].title, "#2");

        // Tab 0 is centered around middle
        let tab0_start = bar.items[0].start_col;
        assert_eq!(
            bar.handle_click(tab0_start + 1),
            Some(TabBarAction::SelectTab(0))
        );

        let tab1_start = bar.items[1].start_col;
        assert_eq!(
            bar.handle_click(tab1_start + 1),
            Some(TabBarAction::SelectTab(1))
        );
    }

    #[test]
    fn test_tabbar_numbered_labels() {
        let mut bar = TabBar::new(TabBarPosition::Bottom);
        let tabs = [
            (1, "#1", None),
            (2, "2", None),
            (3, "", None),
            (4, "logs", None),
            (5, "#dev", None),
        ];
        bar.layout_tabs(&tabs, 0, 120);

        assert_eq!(bar.items[0].title, "#1");
        assert_eq!(bar.items[1].title, "#2");
        assert_eq!(bar.items[2].title, "#3");
        assert_eq!(bar.items[3].title, "#4:logs");
        assert_eq!(bar.items[4].title, "#dev");
    }
}

#[test]
fn test_attention_latch_and_dirty_economics() {
        let mut bar = TabBar::new(TabBarPosition::Bottom);
        assert!(bar.dirty, "fresh bar must draw");
        bar.dirty = false;
        bar.prev_attention = vec![None];

        // Same badges, no overlay: the gate must skip entirely.
        bar.note_attention(&[None]);
        assert!(!bar.dirty, "identical attention must not re-dirty");

        // Badge appears -> dirty via the latch.
        bar.note_attention(&[Some(Attention::Bell)]);
        assert!(bar.dirty, "badge change must dirty the bar");
        bar.dirty = false;

        // Explicit structural dirty (mark_dirty path from Session mutations).
        bar.mark_dirty();
        assert!(bar.dirty);
    }

#[test]
    fn test_tabbar_attention_badges() {
    let mut bar = TabBar::new(TabBarPosition::Bottom);
    let plain = [(1, "build", None), (2, "logs", None), (3, "chat", None)];
    bar.layout_tabs(&plain, 0, 120);
    assert!(bar.items.iter().all(|i| i.badge.is_none()));
    let plain_widths: Vec<u16> = bar.items.iter().map(|i| i.end_col - i.start_col).collect();

    let badged = [
        (1, "build", Some('●')), // active tab: badge suppressed by contract
        (2, "logs", Some('⚠')),
        (3, "chat", None),
    ];
    bar.layout_tabs(&badged, 0, 120);
    assert_eq!(
        bar.items[0].badge,
        Some('●'),
        "layout is dumb on purpose: Session decides what earns a badge"
    );
    assert_eq!(bar.items[1].badge, Some('⚠'));
    let badged_widths: Vec<u16> = bar.items.iter().map(|i| i.end_col - i.start_col).collect();
    assert_eq!(
        badged_widths[1],
        plain_widths[1] + 2,
        "badge reserves ' glyph' columns"
    );

    let mut compositor = Compositor::new(120, 3);
    let theme = Theme::default();
    bar.draw(&mut compositor, &theme);
    let row = compositor.front_row(2); // Bottom position, rows=3
    let rendered: String = row
        .iter()
        .filter_map(|c| char::from_u32(c.codepoint))
        .collect();
    assert!(
        rendered.contains('⚠'),
        "badge glyph painted, got {:?}",
        rendered
    );
    assert!(
        row.iter()
            .any(|c| c.codepoint == '⚠' as u32 && c.fg_color == theme.attention_badge),
        "badge painted with attention color"
    );
}
