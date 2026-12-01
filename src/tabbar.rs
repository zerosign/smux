use crate::bsp::Rect;
use crate::cell::TerminalCell;
use crate::compositor::{Compositor, RowCursor, Widget};
use crate::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabBarPosition {
    Top,
    Bottom,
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
    pub start_col: u16,
    pub end_col: u16,
}

#[derive(Debug, Clone)]
pub struct TabBar {
    pub position: TabBarPosition,
    pub items: Vec<TabItem>,
    pub active_idx: usize,
    pub bounds: Rect,
}

impl TabBar {
    pub fn new(position: TabBarPosition) -> Self {
        Self {
            position,
            items: Vec::new(),
            active_idx: 0,
            bounds: Rect::new(0, 0, 0, 1),
        }
    }

    #[inline(always)]
    pub fn row(&self, screen_rows: u16) -> u16 {
        match self.position {
            TabBarPosition::Top => 0,
            TabBarPosition::Bottom => screen_rows.saturating_sub(1),
        }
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

    pub fn layout_tabs(&mut self, tabs: &[(u32, &str)], active_idx: usize, screen_cols: u16) {
        const ACTIVE_PREFIX_COLS: usize = 2; // "● "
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
            .map(|&(id, title)| Self::format_tab_label(id, title))
            .collect();

        let lengths: Vec<u16> = labels
            .iter()
            .enumerate()
            .map(|(idx, label)| {
                let extra = if idx == active_idx {
                    ACTIVE_PREFIX_COLS
                } else {
                    0
                };
                (label.len() + extra) as u16
            })
            .collect();

        let total_spacing = TAB_GAP_COLS * (tabs.len().saturating_sub(1)) as u16;
        let total_text_len: u16 = lengths.iter().sum::<u16>() + total_spacing;

        let start_col = if screen_cols > total_text_len {
            (screen_cols - total_text_len) / 2
        } else {
            FALLBACK_START_COL
        };

        let mut curr_col = start_col;
        for (idx, label) in labels.into_iter().enumerate() {
            let item_len = lengths[idx];
            let end_col = (curr_col + item_len).min(screen_cols);

            self.items.push(TabItem {
                tab_idx: idx,
                title: label,
                start_col: curr_col,
                end_col,
            });

            curr_col = end_col + TAB_GAP_COLS;
            if curr_col >= screen_cols {
                break;
            }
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
}

impl Widget for TabBar {
    #[inline(always)]
    fn bounds(&self) -> Rect {
        self.bounds
    }

    fn draw(&mut self, compositor: &mut Compositor, theme: &Theme) {
        let screen = compositor.size();
        let tab_row = self.row(screen.height as u16) as usize;
        self.bounds = Rect::new(0, tab_row as u16, screen.width as u16, 1);
        if tab_row >= screen.height {
            return;
        }

        let front_bar = compositor.front_row_mut(tab_row);
        for cell in front_bar.iter_mut() {
            *cell = TerminalCell::new(' ', 0xFFFFFFFF, theme.tab_bar_bg);
        }

        for item in &self.items {
            let mut cursor = RowCursor::new(front_bar, item.start_col as usize, screen.width);
            if item.tab_idx == self.active_idx {
                cursor.write_str("●", theme.tab_bullet, theme.tab_bar_bg, true);
                cursor.write_str(" ", 0xFFFFFFFF, theme.tab_bar_bg, false);
                cursor.write_str(&item.title, theme.tab_active_fg, theme.tab_bar_bg, true);
            } else {
                cursor.write_str(&item.title, theme.tab_inactive_fg, theme.tab_bar_bg, false);
            }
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
        let tabs = [(1, "#1"), (2, "#2")];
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
        let tabs = [(1, "#1"), (2, "2"), (3, ""), (4, "logs"), (5, "#dev")];
        bar.layout_tabs(&tabs, 0, 120);

        assert_eq!(bar.items[0].title, "#1");
        assert_eq!(bar.items[1].title, "#2");
        assert_eq!(bar.items[2].title, "#3");
        assert_eq!(bar.items[3].title, "#4:logs");
        assert_eq!(bar.items[4].title, "#dev");
    }
}
