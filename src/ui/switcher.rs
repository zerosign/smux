use crate::layout::bsp::Rect;
#[cfg(feature = "choose-tree")]
use crate::layout::bsp::GridSize;
#[cfg(feature = "choose-tree")]
use crate::term::cell::TerminalCell;
use crate::ui::compositor::{Compositor, Widget};
#[cfg(feature = "choose-tree")]
use crate::ui::compositor::RowCursor;
#[cfg(feature = "choose-tree")]
use crate::layout::geom::{CellSize, ColSpan, Insets, cells};
use crate::ui::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneSwitcherTarget {
    Tab { tab_idx: usize },
    Pane { tab_idx: usize, pane_id: u32 },
    StashedPane { pane_id: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneSwitcherEntry {
    target: PaneSwitcherTarget,
    title: String,
    detail: String,
    is_active: bool,
    is_stashed: bool,
    depth: usize,
}

impl PaneSwitcherEntry {
    #[inline]
    #[must_use]
    pub const fn target(&self) -> PaneSwitcherTarget {
        self.target
    }

    #[must_use]
    pub fn tab(
        tab_idx: usize,
        tab_id: u32,
        title: &str,
        pane_count: usize,
        is_active: bool,
    ) -> Self {
        let tab_title = if title.is_empty() {
            format!("#{tab_id}")
        } else {
            title.to_string()
        };
        let detail = if pane_count == 1 {
            "[1 pane]".to_string()
        } else {
            format!("[{pane_count} panes]")
        };
        Self {
            target: PaneSwitcherTarget::Tab { tab_idx },
            title: format!("{tab_idx}: \"{tab_title}\""),
            detail,
            is_active,
            is_stashed: false,
            depth: 0,
        }
    }

    #[must_use]
    pub fn pane(
        tab_idx: usize,
        pane_id: u32,
        proc_name: &str,
        size: (u16, u16),
        is_active: bool,
        is_last: bool,
    ) -> Self {
        let branch = if is_last { "└─" } else { "├─" };
        Self {
            target: PaneSwitcherTarget::Pane { tab_idx, pane_id },
            title: format!("  {branch} Pane #{pane_id}: \"{proc_name}\""),
            detail: format!("[{}x{}]", size.0, size.1),
            is_active,
            is_stashed: false,
            depth: 1,
        }
    }

    #[must_use]
    pub fn stashed(pane_id: u32, proc_name: &str, elapsed_secs: u64, is_last: bool) -> Self {
        let branch = if is_last { "└─" } else { "├─" };
        let time_str = if elapsed_secs < 60 {
            format!("{elapsed_secs}s ago")
        } else {
            format!("{}m ago", elapsed_secs / 60)
        };
        Self {
            target: PaneSwitcherTarget::StashedPane { pane_id },
            title: format!("  {branch} [Stashed] Pane #{pane_id}: \"{proc_name}\""),
            detail: format!("[stashed {time_str}]"),
            is_active: false,
            is_stashed: true,
            depth: 1,
        }
    }
}

/// The ONE display form of an entry row (docs/65 Rule 6: State/Layout/View).
/// LAYOUT measures it, VIEW paints it — they can no longer disagree, which
/// is exactly what the old magic-numbered `display_len` allowed.
#[cfg(feature = "choose-tree")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryLine<'a> {
    pub prefix: &'static str,
    pub title: &'a str,
    pub sep: &'static str,
    pub detail: &'a str,
    pub badge: &'static str,
}

#[cfg(feature = "choose-tree")]
pub const PREFIX_SELECTED: &str = "▶ ";
#[cfg(feature = "choose-tree")]
pub const PREFIX_PLAIN: &str = "  ";
#[cfg(feature = "choose-tree")]
pub const SEP: &str = " ";
#[cfg(feature = "choose-tree")]
pub const BADGE_ACTIVE: &str = " ● active";
#[cfg(feature = "choose-tree")]
pub const BADGE_STASHED: &str = " ⚑ stashed";

#[cfg(feature = "choose-tree")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryBadge {
    Active,
    Stashed,
    None,
}

#[cfg(feature = "choose-tree")]
impl EntryBadge {
    const fn text(self) -> &'static str {
        match self {
            Self::Active => BADGE_ACTIVE,
            Self::Stashed => BADGE_STASHED,
            Self::None => "",
        }
    }

    const fn fg(self, theme: &Theme) -> u32 {
        match self {
            Self::Active => theme.overlay_active_badge,
            Self::Stashed => theme.overlay_stashed_badge,
            Self::None => 0,
        }
    }
}

#[cfg(feature = "choose-tree")]
#[derive(Debug, Clone, Copy)]
struct StyledSpan<'a> {
    text: &'a str,
    fg: u32,
    bold: bool,
}

#[cfg(feature = "choose-tree")]
impl StyledSpan<'_> {
    #[inline]
    fn paint(self, cursor: &mut RowCursor<'_>, bg: u32) {
        cursor.write_str(self.text, self.fg, bg, self.bold);
    }
}

#[cfg(feature = "choose-tree")]
struct EntryRowView<'a> {
    bg: u32,
    spans: [StyledSpan<'a>; 5],
}

#[cfg(feature = "choose-tree")]
impl<'a> EntryRowView<'a> {
    fn from_entry(entry: &'a PaneSwitcherEntry, is_selected: bool, theme: &Theme) -> Self {
        let line = entry.line(is_selected);
        let badge = entry.badge();

        let (bg, prefix_fg, sep_fg, detail_fg) = if is_selected {
            (
                theme.overlay_selected_bg,
                theme.selection_fg,
                theme.selection_fg,
                theme.overlay_detail_selected,
            )
        } else {
            (
                theme.overlay_inner_bg,
                theme.overlay_title,
                theme.overlay_detail,
                theme.overlay_detail,
            )
        };

        let (title_fg, title_bold) = match (is_selected, entry.is_stashed, entry.depth == 0) {
            (true, _, _) => (theme.selection_fg, true),
            (false, true, _) => (theme.overlay_stashed_badge, true),
            (false, false, true) => (theme.overlay_border, true),
            (false, false, false) => (theme.overlay_title, false),
        };

        Self {
            bg,
            spans: [
                StyledSpan { text: line.prefix, fg: prefix_fg, bold: is_selected },
                StyledSpan { text: line.title, fg: title_fg, bold: title_bold },
                StyledSpan { text: line.sep, fg: sep_fg, bold: false },
                StyledSpan { text: line.detail, fg: detail_fg, bold: false },
                StyledSpan { text: line.badge, fg: badge.fg(theme), bold: true },
            ],
        }
    }

    fn paint(self, cursor: &mut RowCursor<'_>) {
        for span in self.spans {
            span.paint(cursor, self.bg);
        }
        cursor.fill(self.bg);
    }
}

#[cfg(feature = "choose-tree")]
impl EntryLine<'_> {
    /// Width in cells of the painted row (chars == cells under the
    /// narrow-presentation rule `RowCursor` itself assumes).
    #[inline]
    #[must_use]
    pub fn measure(&self) -> usize {
        crate::term::cell::text_cells(self.prefix)
            + crate::term::cell::text_cells(self.title)
            + crate::term::cell::text_cells(self.sep)
            + crate::term::cell::text_cells(self.detail)
            + crate::term::cell::text_cells(self.badge)
    }
}

#[cfg(feature = "choose-tree")]
impl PaneSwitcherEntry {
    const fn badge(&self) -> EntryBadge {
        if self.is_active {
            EntryBadge::Active
        } else if self.is_stashed {
            EntryBadge::Stashed
        } else {
            EntryBadge::None
        }
    }

    #[must_use]
    pub fn line(&self, is_selected: bool) -> EntryLine<'_> {
        EntryLine {
            prefix: if is_selected {
                PREFIX_SELECTED
            } else {
                PREFIX_PLAIN
            },
            title: &self.title,
            sep: SEP,
            detail: &self.detail,
            badge: self.badge().text(),
        }
    }

    /// Layout-side width. Selection-invariant by construction: both prefix
    /// forms are 2 cells and the badge depends only on flags.
    #[must_use]
    pub fn display_len(&self) -> usize {
        self.line(false).measure()
    }
}

#[cfg(feature = "choose-tree")]
#[derive(Debug, Clone)]
pub struct PaneSwitcher {
    selected_idx: usize,
    scroll_offset: usize,
    entries: Vec<PaneSwitcherEntry>,
    bounds: Rect,
}

/// Outcome of feeding a stdin chunk to the open choose-tree. The routing
/// itself lives with the feature (docs/65: one owner per feature); `main.rs`
/// keeps only the side-effects that belong to the Session.
#[derive(Debug, PartialEq, Eq)]
pub enum SwitcherInput {
    /// Selection moved — host must re-render.
    Render,
    /// Apply this target (Enter / numeric quick-select).
    Select(PaneSwitcherTarget),
    /// Close the menu (Esc / q / Q / Ctrl-C, or Enter on an empty list).
    Close,
    /// Uninteresting keystroke: swallowed, menu stays open.
    Swallow,
}

#[cfg(feature = "choose-tree")]
impl PaneSwitcher {
    #[inline]
    #[must_use]
    pub const fn is_enabled() -> bool {
        true
    }

    /// Complete input routing for the choose-tree modal.
    pub fn handle_input(&mut self, bytes: &[u8]) -> SwitcherInput {
        match bytes {
            // Navigate Up: Up arrow or k / K
            b"\x1b[A" | b"k" | b"K" => {
                self.move_up();
                SwitcherInput::Render
            }
            // Navigate Down: Down arrow or j / J
            b"\x1b[B" | b"j" | b"J" => {
                self.move_down();
                SwitcherInput::Render
            }
            // Jump to top: g or Home
            b"g" | b"\x1b[H" => {
                self.move_top();
                SwitcherInput::Render
            }
            // Jump to bottom: G or End
            b"G" | b"\x1b[F" => {
                self.move_bottom();
                SwitcherInput::Render
            }
            // Select: Enter
            b"\r" | b"\n" => match self.current_target() {
                Some(target) => SwitcherInput::Select(target),
                None => SwitcherInput::Close,
            },
            // Exit without selection: Esc, q, Q, Ctrl+C
            b"\x1b" | b"q" | b"Q" | b"\x03" => SwitcherInput::Close,
            // Quick numeric select: 0..=9
            [b'0'..=b'9'] => match self.target_for_tab((bytes[0] - b'0') as usize) {
                Some(target) => SwitcherInput::Select(target),
                None => SwitcherInput::Swallow,
            },
            _ => SwitcherInput::Swallow,
        }
    }
}

#[cfg(feature = "choose-tree")]
impl PaneSwitcher {
    #[must_use]
    pub fn new(entries: Vec<PaneSwitcherEntry>, initial_selected: usize) -> Self {
        let selected_idx = initial_selected.min(entries.len().saturating_sub(1));
        Self {
            selected_idx,
            scroll_offset: 0,
            entries,
            bounds: Rect::new(0, 0, 0, 0),
        }
    }

    pub fn move_up(&mut self) {
        if self.selected_idx > 0 {
            self.selected_idx -= 1;
        }
    }

    pub fn move_down(&mut self) {
        if self.selected_idx + 1 < self.entries.len() {
            self.selected_idx += 1;
        }
    }

    pub fn move_top(&mut self) {
        self.selected_idx = 0;
    }

    pub fn move_bottom(&mut self) {
        if !self.entries.is_empty() {
            self.selected_idx = self.entries.len() - 1;
        }
    }

    #[must_use]
    pub fn current_target(&self) -> Option<PaneSwitcherTarget> {
        self.entries.get(self.selected_idx).map(|e| e.target)
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn entries(&self) -> &[PaneSwitcherEntry] {
        &self.entries
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) const fn selected_idx(&self) -> usize {
        self.selected_idx
    }

    #[must_use]
    pub fn target_for_tab(&self, tab_num: usize) -> Option<PaneSwitcherTarget> {
        self.entries.iter().find_map(|e| {
            if let PaneSwitcherTarget::Tab { tab_idx } = e.target
                && tab_idx == tab_num
            {
                return Some(e.target);
            }
            None
        })
    }

    #[must_use]
    pub fn contains(&self, col_1based: u16, row_1based: u16) -> bool {
        self.bounds
            .contains(col_1based.saturating_sub(1), row_1based.saturating_sub(1))
    }

    pub fn click(
        &mut self,
        col_1based: u16,
        row_1based: u16,
    ) -> Option<PaneSwitcherTarget> {
        let c = col_1based.saturating_sub(1);
        let r = row_1based.saturating_sub(1);
        // Flat panel (docs/65 UI pass): entry rows span `bounds.y + 1 ..
        // bottom()` — the old bottom border row no longer exists, so it must
        // NOT be reserved out of the click zone (the header row at
        // bounds.y is the old top border and stays excluded).
        let body = self.bounds.inset(Insets {
            top: 1,
            ..Insets::ZERO
        });
        if body.contains(c, r) {
            let row_offset = (r - body.y) as usize;
            let target_idx = self.scroll_offset + row_offset;
            if target_idx < self.entries.len() {
                self.selected_idx = target_idx;
                return Some(self.entries[target_idx].target);
            }
        }
        None
    }
}

#[cfg(feature = "choose-tree")]
impl PaneSwitcher {
    fn layout_box(&mut self, screen: GridSize, header_len: usize) -> usize {
        // LAYOUT (docs/65): measure via the VIEW's content format, size via
        // shared CellSize algebra, place via Rect::centered_in — the same
        // primitives the tab bar and future popups compose.
        let content_cols = self
            .entries
            .iter()
            .map(|e| CellSize::new(e.display_len(), 1))
            .fold(CellSize::new(header_len, 1), CellSize::max)
            .cols;
        let chrome = 2; // one space of gap each side (flat panel, no border glyphs)
        let box_w = CellSize::new(content_cols, 1)
            .padded(chrome, 0)
            .fit_within(CellSize::new(screen.width.saturating_sub(2), usize::MAX))
            .cols
            .max(header_len + chrome);

        let content_h = self
            .entries
            .len()
            .min(screen.height.saturating_sub(2))
            .max(1);
        self.bounds = Rect::centered_in(screen, CellSize::new(box_w, content_h + 1));

        if self.selected_idx < self.scroll_offset {
            self.scroll_offset = self.selected_idx;
        }
        if self.selected_idx >= self.scroll_offset + content_h {
            self.scroll_offset = self.selected_idx.saturating_sub(content_h - 1);
        }
        content_h
    }

    fn draw_entry_row(
        row_cells: &mut [TerminalCell],
        span: ColSpan,
        entry: Option<&PaneSwitcherEntry>,
        is_selected: bool,
        theme: &Theme,
    ) {
        let mut cursor = RowCursor::new(row_cells, span);
        match entry {
            Some(entry) => EntryRowView::from_entry(entry, is_selected, theme).paint(&mut cursor),
            None => cursor.fill(theme.overlay_inner_bg),
        }
    }
}

#[cfg(feature = "choose-tree")]
impl Widget for PaneSwitcher {
    #[inline]
    fn bound(&self) -> Rect {
        self.bounds
    }

    fn layout(&mut self, screen: GridSize) -> Insets {
        if screen.width >= 20 && screen.height >= 5 && !self.entries.is_empty() {
            let header_len = crate::term::cell::text_cells(" Windows, Panes & Stash ")
                + crate::term::cell::text_cells("[j/k: Move | Enter: Select/Restore | Esc: Exit]");
            let _ = self.layout_box(screen, header_len);
        }
        Insets::ZERO
    }

    fn draw(&mut self, compositor: &mut Compositor, theme: &Theme) {
        let screen = compositor.size();
        if screen.width < 20 || screen.height < 5 || self.entries.is_empty() {
            return;
        }

        let title_prefix = " Windows, Panes & Stash ";
        let shortcuts = "[j/k: Move | Enter: Select/Restore | Esc: Exit]";
        let header_len = crate::term::cell::text_cells(title_prefix) + crate::term::cell::text_cells(shortcuts);
        let content_h = self.layout_box(screen, header_len);

        // Flat panel pass (docs/65 UI decision: "flat + gap, keep resize"):
        // one background fill for the whole bounds, zero box glyphs anywhere.
        // The inner padding is a box-model inset, not `x + 1 .. right - 1`.
        let panel_bg = theme.overlay_inner_bg;
        let panel = self
            .bounds
            .clip(Rect::new(0, 0, cells(screen.width), cells(screen.height)));
        let pad = Insets::symmetric(0, 1);
        let inner = panel.inset(pad);

        for r in panel.y as usize..panel.bottom() as usize {
            let row = compositor.front_row_dirty_mut(r);
            RowCursor::new(row, panel.content_span()).fill(panel_bg);
        }

        // Header line: title, shortcuts, and right-aligned scroll hints.
        let more_up = self.scroll_offset > 0;
        let more_down = self.scroll_offset + content_h < self.entries.len();
        let hint: &str = match (more_up, more_down) {
            (true, true) => "[▲▼ more]",
            (true, false) => "[▲ more]",
            (false, true) => "[▼ more]",
            (false, false) => "",
        };
        {
            let top = compositor.front_row_mut(panel.y as usize);
            let mut cursor = RowCursor::new(top, inner.content_span());
            cursor.write_str(title_prefix, theme.overlay_title, panel_bg, true);
            cursor.write_str(shortcuts, theme.overlay_shortcuts, panel_bg, false);
            if !hint.is_empty() {
                let hint_start = inner
                    .right()
                    .saturating_sub(cells(crate::term::cell::text_cells(hint)) + 1)
                    .max(inner.x);
                RowCursor::new(
                    top,
                    ColSpan::new(hint_start as usize, inner.right() as usize),
                )
                .write_str(hint, theme.overlay_border, panel_bg, true);
            }
        }

        // Entry rows (row indexing box_y + 1 + r is unchanged: the header
        // occupies the old border row, so mouse click mapping stays valid).
        for r in 0..content_h {
            let row_idx = panel.y as usize + 1 + r;
            if row_idx >= screen.height {
                break;
            }
            let entry_idx = self.scroll_offset + r;
            let row_cells = compositor.front_row_dirty_mut(row_idx);
            Self::draw_entry_row(
                row_cells,
                inner.content_span(),
                self.entries.get(entry_idx),
                entry_idx == self.selected_idx,
                theme,
            );
        }
    }
}

#[cfg(not(feature = "choose-tree"))]
#[derive(Debug, Clone, Default)]
pub struct PaneSwitcher;

#[cfg(not(feature = "choose-tree"))]
impl PaneSwitcher {
    #[inline]
    #[must_use]
    pub const fn is_enabled() -> bool {
        false
    }

    #[inline]
    #[must_use]
    pub fn new(_entries: Vec<PaneSwitcherEntry>, _initial_selected: usize) -> Self {
        Self
    }

    #[inline]
    pub fn handle_input(&mut self, _: &[u8]) -> SwitcherInput {
        SwitcherInput::Close
    }

    #[inline]
    pub fn click(&mut self, _: u16, _: u16) -> Option<PaneSwitcherTarget> {
        None
    }

    #[inline]
    #[must_use]
    pub const fn contains(&self, _: u16, _: u16) -> bool {
        false
    }

    #[inline]
    pub fn move_up(&mut self) {}

    #[inline]
    pub fn move_down(&mut self) {}

    #[inline]
    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        false
    }
}

#[cfg(not(feature = "choose-tree"))]
impl Widget for PaneSwitcher {
    #[inline]
    fn bound(&self) -> Rect {
        Rect::new(0, 0, 0, 0)
    }

    #[inline]
    fn layout(&mut self, _: crate::layout::bsp::GridSize) -> crate::layout::geom::Insets {
        crate::layout::geom::Insets::ZERO
    }

    #[inline]
    fn draw(&mut self, _: &mut Compositor, _: &Theme) {}
}

#[cfg(all(test, feature = "choose-tree"))]
mod tests {
    use super::*;

    #[test]
    fn test_pane_switcher_navigation_and_clamping() {
        let entries = vec![
            PaneSwitcherEntry {
                target: PaneSwitcherTarget::Tab { tab_idx: 0 },
                title: "Tab #1".into(),
                detail: "[1 pane]".into(),
                is_active: true,
                is_stashed: false,
                depth: 0,
            },
            PaneSwitcherEntry {
                target: PaneSwitcherTarget::Pane {
                    tab_idx: 0,
                    pane_id: 1,
                },
                title: "Pane #1".into(),
                detail: "[120x40]".into(),
                is_active: true,
                is_stashed: false,
                depth: 1,
            },
            PaneSwitcherEntry {
                target: PaneSwitcherTarget::StashedPane { pane_id: 2 },
                title: "Pane #2 (antigravity)".into(),
                detail: "[stashed]".into(),
                is_active: false,
                is_stashed: true,
                depth: 1,
            },
        ];

        let mut state = PaneSwitcher::new(entries, 0);
        assert_eq!(state.selected_idx, 0);

        state.move_down();
        assert_eq!(state.selected_idx, 1);
        assert_eq!(
            state.current_target(),
            Some(PaneSwitcherTarget::Pane {
                tab_idx: 0,
                pane_id: 1
            })
        );

        state.move_down();
        assert_eq!(state.selected_idx, 2);
        assert_eq!(
            state.current_target(),
            Some(PaneSwitcherTarget::StashedPane { pane_id: 2 })
        );

        state.move_bottom();
        assert_eq!(state.selected_idx, 2);

        state.move_top();
        assert_eq!(state.selected_idx, 0);
    }

    #[test]
    fn mouse_click_maps_last_entry_row_of_flat_panel() {
        let entries = vec![
            PaneSwitcherEntry {
                target: PaneSwitcherTarget::Tab { tab_idx: 0 },
                title: "#1".into(),
                detail: "zsh".into(),
                is_active: true,
                is_stashed: false,
                depth: 0,
            },
            PaneSwitcherEntry {
                target: PaneSwitcherTarget::Pane {
                    tab_idx: 0,
                    pane_id: 1,
                },
                title: "Pane #1".into(),
                detail: "[80x24]".into(),
                is_active: true,
                is_stashed: false,
                depth: 1,
            },
        ];
        let mut s = PaneSwitcher::new(entries.clone(), 0);
        let content_h = s.layout_box(
            crate::layout::bsp::GridSize::new(80, 24),
            "Windows, Panes & Stash".chars().count(),
        );
        assert_eq!(content_h, 2);
        // Last entry row sits at bounds.bottom() - 1 (was the border row).
        let last_row = s.bounds.bottom() - 1;
        let target = s.click(s.bounds.x + 1, last_row + 1);
        assert_eq!(target, Some(entries[1].target()));
        assert_eq!(s.selected_idx, 1);
        // Header row (old top border) selects nothing.
        assert_eq!(s.click(s.bounds.x + 1, s.bounds.y + 1), None);
    }

    #[test]
    fn display_len_measures_the_painted_line_exactly() {
        let e = PaneSwitcherEntry {
            target: PaneSwitcherTarget::Pane {
                tab_idx: 0,
                pane_id: 1,
            },
            title: "Pane #1".into(),
            detail: "[80x24]".into(),
            is_active: true,
            is_stashed: false,
            depth: 1,
        };
        // "  " + "Pane #1" + " " + "[80x24]" + " ● active" = 2+7+1+7+9 = 26
        // (old magic constants would have said 10 for the badge — one cell
        //  of padding that no longer exists now that layout measures THE
        //  format the view writes).
        assert_eq!(e.display_len(), 26);
        // Selection-invariant: both prefix forms are two cells.
        assert_eq!(e.line(true).measure(), e.line(false).measure());
        // The badge string is THE shared constant the view writes.
        assert_eq!(e.line(false).badge, BADGE_ACTIVE);
        let plain = PaneSwitcherEntry {
            title: "t".into(),
            detail: "d".into(),
            is_active: false,
            is_stashed: false,
            ..e.clone()
        };
        assert_eq!(plain.display_len(), 2 + 1 + 1 + 1);
        assert_eq!(plain.line(false).badge, "");
    }

    #[test]
    fn test_handle_input_routing() {
        let entries = vec![
            PaneSwitcherEntry {
                target: PaneSwitcherTarget::Tab { tab_idx: 0 },
                title: "#1".into(),
                detail: "zsh".into(),
                is_active: true,
                is_stashed: false,
                depth: 0,
            },
            PaneSwitcherEntry {
                target: PaneSwitcherTarget::Pane {
                    tab_idx: 0,
                    pane_id: 1,
                },
                title: "Pane #1".into(),
                detail: "[80x24]".into(),
                is_active: true,
                is_stashed: false,
                depth: 1,
            },
        ];
        let mut s = PaneSwitcher::new(entries, 0);

        // Navigation -> Render, and moves the selection.
        assert_eq!(s.handle_input(b"j"), SwitcherInput::Render);
        assert_eq!(s.selected_idx, 1);
        assert_eq!(s.handle_input(b"\x1b[A"), SwitcherInput::Render);
        assert_eq!(s.selected_idx, 0);
        assert_eq!(s.handle_input(b"G"), SwitcherInput::Render);
        assert_eq!(s.selected_idx, 1);

        // Enter selects the current target.
        assert_eq!(
            s.handle_input(b"\r"),
            SwitcherInput::Select(PaneSwitcherTarget::Pane {
                tab_idx: 0,
                pane_id: 1
            })
        );

        // Numeric quick-select maps to a tab; out-of-range digits are swallowed.
        assert_eq!(
            s.handle_input(b"0"),
            SwitcherInput::Select(PaneSwitcherTarget::Tab { tab_idx: 0 })
        );
        assert_eq!(s.handle_input(b"7"), SwitcherInput::Swallow);

        // Exits.
        assert_eq!(s.handle_input(b"q"), SwitcherInput::Close);
        assert_eq!(s.handle_input(b"\x03"), SwitcherInput::Close);
        assert_eq!(s.handle_input(b"\x1b"), SwitcherInput::Close);
        // Anything else is swallowed while the menu is open.
        assert_eq!(s.handle_input(b"hello"), SwitcherInput::Swallow);
    }

    #[test]
    fn light_theme_selected_row_uses_theme_selection_fg() {
        let theme = Theme::light();
        let entry = PaneSwitcherEntry {
            target: PaneSwitcherTarget::Pane {
                tab_idx: 0,
                pane_id: 1,
            },
            title: "Pane #1".into(),
            detail: "[80x24]".into(),
            is_active: true,
            is_stashed: false,
            depth: 1,
        };

        let selected = EntryRowView::from_entry(&entry, true, &theme);
        assert_eq!(selected.bg, theme.overlay_selected_bg);
        assert_eq!(selected.spans[0].fg, theme.selection_fg);
        assert_eq!(selected.spans[1].fg, theme.selection_fg);
        assert_eq!(selected.spans[2].fg, theme.selection_fg);

        let unselected = EntryRowView::from_entry(&entry, false, &theme);
        assert_eq!(unselected.bg, theme.overlay_inner_bg);
        assert_eq!(unselected.spans[2].fg, theme.overlay_detail);
    }
}
