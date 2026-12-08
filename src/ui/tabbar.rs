use crate::layout::bsp::{GridSize, Rect};
use crate::term::cell::{TerminalCell, text_cells};
use crate::ui::compositor::{Compositor, RowCursor, Widget};
use crate::layout::geom::{ColSpan, Edge, RowFlow, ScreenLayout, cells};
use crate::mux::osc_7501::Attention;
use crate::ui::theme::Theme;

/// Who owns the chrome row's text this frame.
///
/// An enum, not two `Option<&str>` parameters: only one prompt can hold the
/// keyboard at a time, and the old signature let a caller pass both — the
/// later write silently overwrote the earlier one, which is an invisible
/// artifact unless you know the row is single-tenant. Formatting stays with
/// the feature that owns the input (search renders `/needle`, rename renders
/// its prompt); the bar owns the surface, the clip, and the colors.
#[derive(Debug, Clone, Copy)]
pub enum ChromeOverlay<'a> {
    Search(&'a str),
    Rename(&'a str),
}

impl ChromeOverlay<'_> {
    /// Writes the overlay into a chrome row, clipped by the cursor's span.
    pub fn write(&self, cursor: &mut RowCursor<'_>, theme: &Theme) {
        match self {
            ChromeOverlay::Search(text) => {
                cursor.write_str(text, theme.prompt_search_fg, theme.tab_bar_bg, false);
            }
            ChromeOverlay::Rename(input) => {
                let prompt = format!("(rename-tab) {input}_");
                cursor.write_str(&prompt, theme.prompt_rename_fg, theme.tab_bar_bg, false);
            }
        }
    }
}

/// One frame's inputs to the bar: the tab list plus whichever overlay owns
/// the row. Grouped because the row is a single surface — the arguments are
/// only meaningful together, and passing them separately made the bar's API
/// eight parameters wide.
pub struct BarPass<'a> {
    pub tabs: &'a [(u32, &'a str, Option<char>)],
    pub active_idx: usize,
    pub screen_cols: u16,
    pub overlay: Option<ChromeOverlay<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabBarPosition {
    Top,
    Bottom,
}

impl TabBarPosition {
    #[inline]
    #[must_use]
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
    #[must_use]
    pub fn layout(self, screen: GridSize) -> ScreenLayout {
        let screen = Rect::new(0, 0, cells(screen.width), cells(screen.height));
        ScreenLayout::with_chrome(screen, self.edge(), 1)
    }

    /// Parses `"top"` / `"bottom"` from `$SMUX_TAB_BAR` or `tab_bar_position` in `smux.toml`.
    #[must_use]
    pub fn from_env_or_config() -> Self {
        if let Ok(env_pos) = std::env::var("SMUX_TAB_BAR")
            && let Some(pos) = Self::parse(&env_pos)
        {
            return pos;
        }
        if let Some(content) = Theme::read_config_file() {
            for line in content.lines() {
                let trimmed = line.trim();
                if trimmed.starts_with("tab_bar_position")
                    && let Some((_, val)) = trimmed.split_once('=')
                    && let Some(pos) = Self::parse(val)
                {
                    return pos;
                }
            }
        }
        Self::Bottom
    }

    #[must_use]
    pub fn parse(val: &str) -> Option<Self> {
        let s = val.trim().trim_matches('"').trim_matches('\'').trim();
        if s.eq_ignore_ascii_case("top") {
            Some(Self::Top)
        } else if s.eq_ignore_ascii_case("bottom") {
            Some(Self::Bottom)
        } else {
            None
        }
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
    items: Vec<TabItem>,
    active_idx: usize,
    bounds: Rect,
    dirty: bool,
    had_overlay: bool,
    prev_attention: Vec<Option<Attention>>,
}

impl TabBar {
    #[must_use]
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
    #[must_use]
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
    /// overlay owns the row (drawn every frame to stay live), or when an
    /// overlay just vanished (one final pass to erase it). The overlay's TEXT
    /// is caller-formatted; the bar owns the surface, the clip and the colors.
    pub fn draw_if_needed(
        &mut self,
        frame: &BarPass<'_>,
        compositor: &mut Compositor,
        theme: &Theme,
    ) {
        let has_overlay = frame.overlay.is_some();
        if !(self.dirty || has_overlay || self.had_overlay) {
            return;
        }
        self.layout_tabs(frame.tabs, frame.active_idx, frame.screen_cols);
        self.draw(compositor, theme);
        // The overlay is a *layer on the chrome row*, and it paints on the
        // chrome's own background: a raw `DEFAULT_BG` there would leave a
        // differently-colored band wherever a theme tints the bar.
        if let Some(overlay) = frame.overlay {
            let tab_row = self.bounds().y as usize;
            let front_bar = compositor.front_row_dirty_mut(tab_row);
            let mut cursor = RowCursor::new(front_bar, ColSpan::across(frame.screen_cols as usize));
            overlay.write(&mut cursor, theme);
        }
        self.dirty = false;
        self.had_overlay = has_overlay;
    }

    #[inline]
    #[must_use]
    pub fn row(&self, screen_rows: u16) -> u16 {
        self.position
            .layout(GridSize::new(1, screen_rows as usize))
            .chrome
            .y
    }

    fn format_tab_label(id: u32, title: &str) -> String {
        if title.is_empty() || title == id.to_string() {
            format!("#{id}")
        } else if title.starts_with('#') {
            title.to_string()
        } else {
            format!("#{id}:{title}")
        }
    }

    pub fn layout_tabs(
        &mut self,
        tabs: &[(u32, &str, Option<char>)],
        active_idx: usize,
        screen_cols: u16,
    ) {
        const ACTIVE_PREFIX: &str = "● "; // width measured, never assumed
        const TAB_PAD_COLS: usize = 2; // 1 cell left + 1 cell right padding per tab rectangle
        const TAB_GAP_COLS: u16 = 1;
        const FALLBACK_START_COL: u16 = 1;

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
                let badge = tabs[idx].2.map_or(0, |g| 1 + crate::term::cell::char_cells(g));
                TAB_PAD_COLS + text_cells(label) + extra + badge
            })
            .map(cells)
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
                start_col: cells(span.start),
                end_col: cells(span.end),
            });
        }
    }

    #[must_use]
    pub fn handle_click(&self, col: u16) -> Option<TabBarAction> {
        for item in &self.items {
            if col >= item.start_col && col < item.end_col {
                return Some(TabBarAction::SelectTab(item.tab_idx));
            }
        }
        None
    }

    #[inline]
    fn paint_badge(cursor: &mut RowCursor<'_>, item: &TabItem, bg: u32, theme: &Theme) {
        if let Some(glyph) = item.badge {
            cursor.write_str(" ", crate::term::pen::color::DEFAULT_FG_UI, bg, false);
            cursor.write_str(
                glyph.encode_utf8(&mut [0u8; 4]),
                theme.attention_badge,
                bg,
                true,
            );
        }
    }
}

impl Widget for TabBar {
    #[inline]
    fn bounds(&self) -> Rect {
        self.bounds
    }

    fn layout(&mut self, screen: GridSize) -> crate::layout::geom::Insets {
        let layout = self.position.layout(screen);
        self.bounds = layout.chrome;
        match self.position {
            TabBarPosition::Top => crate::layout::geom::Insets {
                top: 1,
                right: 0,
                bottom: 0,
                left: 0,
            },
            TabBarPosition::Bottom => crate::layout::geom::Insets {
                top: 0,
                right: 0,
                bottom: 1,
                left: 0,
            },
        }
    }

    #[inline]
    fn is_dirty(&self) -> bool {
        self.dirty
    }

    fn draw(&mut self, compositor: &mut Compositor, theme: &Theme) {
        let screen = compositor.size();
        let layout = self.position.layout(screen);
        self.bounds = layout.chrome;
        let tab_row = layout.chrome.y as usize;
        if tab_row >= screen.height || layout.chrome.width == 0 {
            return;
        }

        let front_bar = compositor.front_row_dirty_mut(tab_row);
        for cell in front_bar.iter_mut() {
            *cell = TerminalCell::new(' ', crate::term::pen::color::DEFAULT_FG_UI, theme.tab_bar_bg);
        }

        for item in &self.items {
            let active = item.tab_idx == self.active_idx;
            let (fg, bg, bold) = if active {
                (theme.tab_active_fg, theme.tab_active_bg, true)
            } else {
                (theme.tab_inactive_fg, theme.tab_inactive_bg, false)
            };
            let end_col = (item.end_col as usize).min(screen.width);
            let mut cursor = RowCursor::new(
                front_bar,
                ColSpan::new(item.start_col as usize, end_col),
            );
            // Left padding cell of the rectangular tab pill
            cursor.write_str(" ", fg, bg, bold);
            if active {
                cursor.write_str("●", theme.tab_bullet, bg, true);
                cursor.write_str(" ", fg, bg, false);
            }
            cursor.write_str(&item.title, fg, bg, bold);
            Self::paint_badge(&mut cursor, item, bg, theme);
            // Right padding cell(s) to close the rectangle cleanly
            cursor.fill(bg);
        }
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
        "badge glyph painted, got {rendered:?}"
    );
    assert!(
        row.iter()
            .any(|c| c.codepoint == '⚠' as u32 && c.fg_color == theme.attention_badge),
        "badge painted with attention color"
    );
}

#[test]
fn test_tabbar_rectangular_pills_and_top_bottom_position() {
    let theme = Theme::tokyo_night();
    let mut bar = TabBar::new(TabBarPosition::Top);
    assert_eq!(TabBarPosition::parse("top"), Some(TabBarPosition::Top));
    assert_eq!(TabBarPosition::parse("\"bottom\""), Some(TabBarPosition::Bottom));

    let tabs = [(1, "one", None), (2, "two", None)];
    bar.layout_tabs(&tabs, 0, 80);
    let mut comp = Compositor::new(80, 10);
    bar.draw(&mut comp, &theme);

    let top_row = comp.front_row(0);
    let t0_s = bar.items[0].start_col as usize;
    let t0_e = bar.items[0].end_col as usize;
    let t1_s = bar.items[1].start_col as usize;
    let t1_e = bar.items[1].end_col as usize;
    // Active tab pill uses tab_active_bg across its full rectangle
    assert!(top_row[t0_s..t0_e]
        .iter()
        .all(|c| c.bg_color == theme.tab_active_bg));
    // Inactive tab pill uses tab_inactive_bg across its full rectangle
    assert!(top_row[t1_s..t1_e]
        .iter()
        .all(|c| c.bg_color == theme.tab_inactive_bg));
    // Gap between pills keeps tab_bar_bg
    assert_eq!(top_row[t0_e].bg_color, theme.tab_bar_bg);
}
