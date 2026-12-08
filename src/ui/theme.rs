use crate::term::pen::color;
use std::path::PathBuf;

/// Unified visual theme palette across all smux UI components
/// (split dividers, tab bar, selection highlighting, and choose-tree modal).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub name: &'static str,

    // Window & Split Dividers
    pub border_active: u32,
    pub border_inactive: u32,

    // Tab Bar (Row 0 or Bottom Row)
    pub tab_bar_bg: u32,
    pub tab_active_bg: u32,
    pub tab_active_fg: u32,
    pub tab_inactive_bg: u32,
    pub tab_inactive_fg: u32,
    pub tab_bullet: u32,
    pub tab_session_idx: u32,

    // Overlay Modals (Choose-Tree Window/Pane Selector)
    pub overlay_border: u32,
    pub overlay_bg: u32,
    pub overlay_inner_bg: u32,
    pub overlay_selected_bg: u32,
    pub overlay_title: u32,
    pub overlay_shortcuts: u32,
    pub overlay_detail: u32,
    pub overlay_detail_selected: u32,
    pub overlay_active_badge: u32,
    pub overlay_stashed_badge: u32,
    /// Attention badge glyph color for tab-bar nudges (docs/62).
    pub attention_badge: u32,
    pub overlay_more_indicator: u32,

    // Chrome-row prompts (search, rename) — text over `tab_bar_bg`
    pub prompt_search_fg: u32,
    pub prompt_rename_fg: u32,

    // Copy-Mode Selection
    pub selection_bg: u32,
    pub selection_fg: u32,
}

impl Default for Theme {
    fn default() -> Self {
        Self::from_env_or_default()
    }
}

impl Theme {
    /// Loads theme from $`SMUX_THEME` env var or ~/.config/smux/smux.toml, falling back to tokyo-night.
    pub fn from_env_or_default() -> Self {
        let mut theme = if let Ok(env_theme) = std::env::var("SMUX_THEME") {
            Self::from_name(&env_theme).unwrap_or_else(Self::tokyo_night)
        } else if let Some(cfg_theme) = Self::read_config_theme() {
            Self::from_name(&cfg_theme).unwrap_or_else(Self::tokyo_night)
        } else if Self::detect_foot_light_mode() {
            Self::light()
        } else {
            Self::tokyo_night()
        };
        if let Some(content) = Self::read_config_file() {
            theme.apply_overrides_from_toml(&content);
        }

        // Check if user requested OLED black menu (e.g. oled_menu = true or menu_bg = "oled")
        if Self::read_config_oled_menu() {
            theme.overlay_bg = color::rgb(0, 0, 0);
            theme.overlay_inner_bg = color::rgb(0, 0, 0);
            theme.overlay_border = color::rgb(0x44, 0x44, 0x55);
        }

        theme
    }

    fn read_config_oled_menu() -> bool {
        let Ok(home) = std::env::var("HOME") else {
            return false;
        };
        let candidates = [
            PathBuf::from(&home).join(".config/smux/smux.toml"),
            PathBuf::from(&home).join(".config/smux/config.toml"),
        ];

        for path in &candidates {
            if let Ok(content) = std::fs::read_to_string(path) {
                for line in content.lines() {
                    let trimmed = line.trim();
                    if (trimmed.starts_with("oled_menu") || trimmed.starts_with("oled"))
                        && let Some((_, val)) = trimmed.split_once('=')
                    {
                        let v = val.trim().trim_matches('"').trim_matches('\'').trim();
                        if v == "true" || v == "1" || v == "oled" || v == "black" {
                            return true;
                        }
                    }
                    if (trimmed.starts_with("menu_bg") || trimmed.starts_with("menu_color"))
                        && let Some((_, val)) = trimmed.split_once('=')
                    {
                        let v = val.trim().trim_matches('"').trim_matches('\'').trim();
                        if v == "oled" || v == "black" || v == "#000000" {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    fn detect_foot_light_mode() -> bool {
        let Ok(home) = std::env::var("HOME") else {
            return false;
        };
        let path = PathBuf::from(home).join(".config/foot/foot.ini");
        if let Ok(content) = std::fs::read_to_string(path) {
            for line in content.lines() {
                let trimmed = line.trim();
                if trimmed.starts_with("initial-color-theme")
                    && let Some((_, val)) = trimmed.split_once('=')
                    && val.trim().eq_ignore_ascii_case("light")
                {
                    return true;
                }
            }
        }
        false
    }

    pub(crate) fn read_config_file() -> Option<String> {
        let home = std::env::var("HOME").ok()?;
        let candidates = [
            PathBuf::from(&home).join(".config/smux/smux.toml"),
            PathBuf::from(&home).join(".config/smux/config.toml"),
        ];
        for path in &candidates {
            if let Ok(content) = std::fs::read_to_string(path) {
                return Some(content);
            }
        }
        None
    }

    fn read_config_theme() -> Option<String> {
        let content = Self::read_config_file()?;
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("theme")
                && let Some((_, val)) = trimmed.split_once('=')
            {
                let name = val.trim().trim_matches('"').trim_matches('\'').trim();
                if !name.is_empty() {
                    return Some(name.to_string());
                }
            }
        }
        None
    }

    #[must_use]
    pub fn parse_color(val: &str) -> Option<u32> {
        let s = val.trim().trim_matches('"').trim_matches('\'').trim();
        if s.eq_ignore_ascii_case("default") {
            return Some(color::DEFAULT_BG);
        }
        let hex = s.strip_prefix('#').unwrap_or(s);
        if hex.len() == 6
            && let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&hex[0..2], 16),
                u8::from_str_radix(&hex[2..4], 16),
                u8::from_str_radix(&hex[4..6], 16),
            )
        {
            return Some(color::rgb(r, g, b));
        }
        None
    }

    pub fn apply_overrides_from_toml(&mut self, content: &str) {
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let Some(c) = Self::parse_color(v) else {
                continue;
            };
            match key {
                "tab_bar_bg" => self.tab_bar_bg = c,
                "tab_active_bg" => self.tab_active_bg = c,
                "tab_active_fg" => self.tab_active_fg = c,
                "tab_inactive_bg" => self.tab_inactive_bg = c,
                "tab_inactive_fg" => self.tab_inactive_fg = c,
                "tab_bullet" => self.tab_bullet = c,
                "border_active" => self.border_active = c,
                "border_inactive" => self.border_inactive = c,
                "attention_badge" => self.attention_badge = c,
                _ => {}
            }
        }
    }

    /// `TokyoNight` Dark Palette (Default smux aesthetic)
    #[must_use]
    pub fn tokyo_night() -> Self {
        Self {
            name: "tokyo-night",
            border_active: color::rgb(0xc0, 0xca, 0xf5), // Silver/Blue (#c0caf5)
            border_inactive: color::rgb(0x3b, 0x42, 0x61), // Dark blue-gray (#3b4261)
            tab_bar_bg: color::DEFAULT_BG,
            tab_active_bg: color::rgb(0x28, 0x34, 0x57),
            tab_active_fg: color::rgb(255, 255, 255),
            tab_inactive_bg: color::rgb(0x1b, 0x1e, 0x2e),
            tab_inactive_fg: color::rgb(0x88, 0x88, 0x88),
            tab_bullet: color::rgb(0x8a, 0xe2, 0x34), // Vibrant green (#8ae234)
            tab_session_idx: color::rgb(0x88, 0x88, 0x88),
            overlay_border: color::rgb(0xc0, 0xca, 0xf5),
            overlay_bg: color::rgb(0x16, 0x16, 0x1e), // TokyoNight dark (#16161e)
            overlay_inner_bg: color::rgb(0x16, 0x16, 0x1e),
            overlay_selected_bg: color::rgb(0x28, 0x34, 0x57), // Selection blue (#283457)
            overlay_title: color::rgb(0x7d, 0xcf, 0xff),       // Cyan (#7dcfff)
            overlay_shortcuts: color::rgb(0xa9, 0xb1, 0xd6),   // Gray (#a9b1d6)
            overlay_detail: color::rgb(0x7a, 0x88, 0xcf),      // Readable muted blue/purple
            overlay_detail_selected: color::rgb(0xbb, 0x9a, 0xf7), // Light purple (#bb9af7)
            overlay_active_badge: color::rgb(0x9e, 0xce, 0x6a), // Green (#9ece6a)
            overlay_stashed_badge: color::rgb(0xe0, 0xaf, 0x68), // Warm orange/yellow (#e0af68)
            attention_badge: color::rgb(0xdb, 0x4b, 0x4b),     // Tokyo Night red (#db4b4b)
            overlay_more_indicator: color::rgb(0xe0, 0xaf, 0x68),
            prompt_search_fg: color::rgb(0xe0, 0xaf, 0x68), // warm yellow
            prompt_rename_fg: color::rgb(0x9e, 0xce, 0x6a), // green
            selection_bg: color::rgb(0x28, 0x34, 0x57),
            selection_fg: color::rgb(255, 255, 255),
        }
    }

    /// Catppuccin Mocha Palette
    #[must_use]
    pub fn catppuccin_mocha() -> Self {
        Self {
            name: "catppuccin-mocha",
            border_active: color::rgb(0x89, 0xb4, 0xfa), // Blue (#89b4fa)
            border_inactive: color::rgb(0x45, 0x47, 0x5a), // Surface1 (#45475a)
            tab_bar_bg: color::DEFAULT_BG,
            tab_active_bg: color::rgb(0x31, 0x32, 0x44),
            tab_active_fg: color::rgb(0xcd, 0xd6, 0xf4), // Text (#cdd6f4)
            tab_inactive_bg: color::rgb(0x18, 0x18, 0x25),
            tab_inactive_fg: color::rgb(0x6c, 0x70, 0x86), // Overlay0 (#6c7086)
            tab_bullet: color::rgb(0xa6, 0xe3, 0xa1),    // Green (#a6e3a1)
            tab_session_idx: color::rgb(0x7f, 0x84, 0x9c), // Subtext1 (#7f849c)
            overlay_border: color::rgb(0x89, 0xb4, 0xfa),
            overlay_bg: color::rgb(0x1e, 0x1e, 0x2e), // Base (#1e1e2e)
            overlay_inner_bg: color::rgb(0x1e, 0x1e, 0x2e),
            overlay_selected_bg: color::rgb(0x31, 0x32, 0x44), // Surface0 (#313244)
            overlay_title: color::rgb(0x89, 0xdc, 0xeb),       // Sky (#89dceb)
            overlay_shortcuts: color::rgb(0xa6, 0xad, 0xc8),   // Subtext0 (#a6adc8)
            overlay_detail: color::rgb(0x93, 0x99, 0xb2),      // Overlay2 (#9399b2)
            overlay_detail_selected: color::rgb(0xcb, 0xa6, 0xf7), // Mauve (#cba6f7)
            overlay_active_badge: color::rgb(0xa6, 0xe3, 0xa1), // Green (#a6e3a1)
            overlay_stashed_badge: color::rgb(0xf9, 0xe2, 0xaf), // Yellow (#f9e2af)
            attention_badge: color::rgb(0xf3, 0x8b, 0xa8),     // Catppuccin red (#f38ba8)
            overlay_more_indicator: color::rgb(0xf9, 0xe2, 0xaf),
            prompt_search_fg: color::rgb(0xf9, 0xe2, 0xaf), // Yellow
            prompt_rename_fg: color::rgb(0xa6, 0xe3, 0xa1), // Green
            selection_bg: color::rgb(0x45, 0x47, 0x5a),
            selection_fg: color::rgb(0xf5, 0xe0, 0xdc),
        }
    }

    /// Gruvbox Dark Palette
    #[must_use]
    pub fn gruvbox() -> Self {
        Self {
            name: "gruvbox-dark",
            border_active: color::rgb(0xeb, 0xdb, 0xb2), // Light0 (#ebdbb2)
            border_inactive: color::rgb(0x50, 0x49, 0x45), // Dark2 (#504945)
            tab_bar_bg: color::DEFAULT_BG,
            tab_active_bg: color::rgb(0x3c, 0x38, 0x36),
            tab_active_fg: color::rgb(0xfb, 0xf1, 0xc7), // Light0_hard (#fbf1c7)
            tab_inactive_bg: color::rgb(0x28, 0x28, 0x28),
            tab_inactive_fg: color::rgb(0x92, 0x83, 0x74), // Gray (#928374)
            tab_bullet: color::rgb(0xb8, 0xbb, 0x26),    // Bright Green (#b8bb26)
            tab_session_idx: color::rgb(0xa8, 0x99, 0x84), // Gray light (#a89984)
            overlay_border: color::rgb(0xd5, 0xc4, 0xa1),
            overlay_bg: color::rgb(0x28, 0x28, 0x28), // Dark0 (#282828)
            overlay_inner_bg: color::rgb(0x28, 0x28, 0x28),
            overlay_selected_bg: color::rgb(0x3c, 0x38, 0x36), // Dark1 (#3c3836)
            overlay_title: color::rgb(0x83, 0xa5, 0x98),       // Bright Blue (#83a598)
            overlay_shortcuts: color::rgb(0xbd, 0xae, 0x93),   // Light4 (#bdae93)
            overlay_detail: color::rgb(0xa8, 0x99, 0x84),      // Gray (#a89984)
            overlay_detail_selected: color::rgb(0xd3, 0x86, 0x9b), // Bright Purple (#d3869b)
            overlay_active_badge: color::rgb(0xb8, 0xbb, 0x26), // Bright Green (#b8bb26)
            overlay_stashed_badge: color::rgb(0xfa, 0xbd, 0x2f), // Bright Yellow (#fabd2f)
            attention_badge: color::rgb(0xfb, 0x49, 0x34),     // Gruvbox red (#fb4934)
            overlay_more_indicator: color::rgb(0xfa, 0xbd, 0x2f),
            prompt_search_fg: color::rgb(0xfa, 0xbd, 0x2f), // Bright Yellow
            prompt_rename_fg: color::rgb(0xb8, 0xbb, 0x26), // Bright Green
            selection_bg: color::rgb(0x50, 0x49, 0x45),
            selection_fg: color::rgb(0xfb, 0xf1, 0xc7),
        }
    }

    /// Nord Palette
    #[must_use]
    pub fn nord() -> Self {
        Self {
            name: "nord",
            border_active: color::rgb(0x88, 0xc0, 0xd0), // Frost Blue (#88c0d0)
            border_inactive: color::rgb(0x4c, 0x56, 0x6a), // Polar Night (#4c566a)
            tab_bar_bg: color::DEFAULT_BG,
            tab_active_bg: color::rgb(0x43, 0x4c, 0x5e),
            tab_active_fg: color::rgb(0xec, 0xef, 0xf4), // Snow Storm (#eceff4)
            tab_inactive_bg: color::rgb(0x2e, 0x34, 0x40),
            tab_inactive_fg: color::rgb(0x4c, 0x56, 0x6a),
            tab_bullet: color::rgb(0xa3, 0xbe, 0x8c), // Aurora Green (#a3be8c)
            tab_session_idx: color::rgb(0xd8, 0xde, 0xe9),
            overlay_border: color::rgb(0x88, 0xc0, 0xd0),
            overlay_bg: color::rgb(0x2e, 0x34, 0x40), // Polar Night (#2e3440)
            overlay_inner_bg: color::rgb(0x2e, 0x34, 0x40),
            overlay_selected_bg: color::rgb(0x43, 0x4c, 0x5e), // Polar Night (#434c5e)
            overlay_title: color::rgb(0x81, 0xa1, 0xc1),       // Frost (#81a1c1)
            overlay_shortcuts: color::rgb(0xd8, 0xde, 0xe9),
            overlay_detail: color::rgb(0x98, 0xa8, 0xc0),
            overlay_detail_selected: color::rgb(0xb4, 0x8e, 0xad), // Aurora Purple (#b48ead)
            overlay_active_badge: color::rgb(0xa3, 0xbe, 0x8c),    // Aurora Green (#a3be8c)
            overlay_stashed_badge: color::rgb(0xeb, 0xcb, 0x8b),   // Aurora Yellow (#ebcb8b)
            attention_badge: color::rgb(0xbf, 0x61, 0x6a),         // Aurora red (#bf616a)
            overlay_more_indicator: color::rgb(0xeb, 0xcb, 0x8b),
            prompt_search_fg: color::rgb(0xeb, 0xcb, 0x8b), // Aurora Yellow
            prompt_rename_fg: color::rgb(0xa3, 0xbe, 0x8c), // Aurora Green
            selection_bg: color::rgb(0x4c, 0x56, 0x6a),
            selection_fg: color::rgb(0xec, 0xef, 0xf4),
        }
    }

    /// Terminal / ANSI Default (Transparent Background, Native Terminal Palette)
    #[must_use]
    pub fn ansi_default() -> Self {
        Self {
            name: "ansi-default",
            border_active: color::ansi(7),   // ANSI White / Default
            border_inactive: color::ansi(8), // ANSI Bright Black / Dim
            tab_bar_bg: color::DEFAULT_BG,
            tab_active_bg: color::ansi(4),
            tab_active_fg: color::DEFAULT_FG,
            tab_inactive_bg: color::ansi(0),
            tab_inactive_fg: color::ansi(8),
            tab_bullet: color::ansi(2), // ANSI Green
            tab_session_idx: color::ansi(8),
            overlay_border: color::ansi(6), // ANSI Cyan
            overlay_bg: color::DEFAULT_BG,
            overlay_inner_bg: color::DEFAULT_BG,
            overlay_selected_bg: color::ansi(4), // ANSI Blue
            overlay_title: color::ansi(6),       // ANSI Cyan
            overlay_shortcuts: color::ansi(7),
            overlay_detail: color::ansi(7), // ANSI Light Gray for high visibility
            overlay_detail_selected: color::rgb(255, 255, 255), // White
            overlay_active_badge: color::ansi(2), // ANSI Green
            overlay_stashed_badge: color::ansi(3), // ANSI Yellow
            attention_badge: color::ansi(1), // ANSI Red
            overlay_more_indicator: color::ansi(3),
            prompt_search_fg: color::ansi(3), // ANSI Yellow
            prompt_rename_fg: color::ansi(2), // ANSI Green
            selection_bg: color::ansi(4),
            selection_fg: color::rgb(255, 255, 255),
        }
    }

    /// Light Theme Palette (Matches light terminal themes, e.g. Foot colors-light / GitHub Light)
    #[must_use]
    pub fn light() -> Self {
        Self {
            name: "light",
            border_active: color::rgb(0x00, 0x55, 0xff), // Royal blue (#0055ff)
            border_inactive: color::rgb(0xcc, 0xcc, 0xcc), // Light gray border (#cccccc)
            tab_bar_bg: color::DEFAULT_BG,
            tab_active_bg: color::rgb(0xdc, 0xe6, 0xf7),
            tab_active_fg: color::rgb(0x1a, 0x1a, 0x1a), // Dark text (#1a1a1a)
            tab_inactive_bg: color::rgb(0xee, 0xee, 0xee),
            tab_inactive_fg: color::rgb(0x77, 0x77, 0x77),
            tab_bullet: color::rgb(0x22, 0x86, 0x3a), // Green (#22863a)
            tab_session_idx: color::rgb(0x77, 0x77, 0x77),
            overlay_border: color::rgb(0x00, 0x55, 0xff), // Blue border (#0055ff)
            overlay_bg: color::rgb(0xff, 0xff, 0xff),     // Clean white background (#ffffff)
            overlay_inner_bg: color::rgb(0xff, 0xff, 0xff),
            overlay_selected_bg: color::rgb(0xe0, 0xe0, 0xe0), // Light selection gray (#e0e0e0)
            overlay_title: color::rgb(0x00, 0x55, 0xff),       // Royal blue
            overlay_shortcuts: color::rgb(0x77, 0x77, 0x77),
            overlay_detail: color::rgb(0x55, 0x55, 0x55),
            overlay_detail_selected: color::rgb(0x86, 0x25, 0xec), // Purple (#8625ec)
            overlay_active_badge: color::rgb(0x22, 0x86, 0x3a),    // Green (#22863a)
            overlay_stashed_badge: color::rgb(0xb2, 0x7a, 0x00),   // Dark gold/yellow (#b27a00)
            attention_badge: color::rgb(0xc9, 0x1a, 0x22),         // Dark red (#c91a22)
            overlay_more_indicator: color::rgb(0xb2, 0x7a, 0x00),
            prompt_search_fg: color::rgb(0xb2, 0x7a, 0x00), // Dark gold
            prompt_rename_fg: color::rgb(0x22, 0x86, 0x3a), // Green
            selection_bg: color::rgb(0xe0, 0xe0, 0xe0),
            selection_fg: color::rgb(0x1a, 0x1a, 0x1a),
        }
    }

    /// True OLED Black Palette (#000000 background for choose-tree modal, tab bar, and borders)
    #[must_use]
    pub fn oled_black() -> Self {
        Self {
            name: "oled-black",
            border_active: color::rgb(0xc0, 0xca, 0xf5),
            border_inactive: color::rgb(0x22, 0x22, 0x22),
            tab_bar_bg: color::DEFAULT_BG,
            tab_active_bg: color::rgb(0x28, 0x34, 0x57),
            tab_active_fg: color::rgb(255, 255, 255),
            tab_inactive_bg: color::rgb(0x12, 0x12, 0x12),
            tab_inactive_fg: color::rgb(0x66, 0x66, 0x66),
            tab_bullet: color::rgb(0x9e, 0xce, 0x6a),
            tab_session_idx: color::rgb(0x66, 0x66, 0x66),
            overlay_border: color::rgb(0x7a, 0xa2, 0xf7),
            overlay_bg: color::rgb(0, 0, 0), // True OLED Black #000000
            overlay_inner_bg: color::rgb(0, 0, 0), // True OLED Black #000000
            overlay_selected_bg: color::rgb(0x28, 0x34, 0x57), // Selection contrast blue
            overlay_title: color::rgb(0x7d, 0xcf, 0xff),
            overlay_shortcuts: color::rgb(0xa9, 0xb1, 0xd6),
            overlay_detail: color::rgb(0x7a, 0x88, 0xcf),
            overlay_detail_selected: color::rgb(0xbb, 0x9a, 0xf7),
            overlay_active_badge: color::rgb(0x9e, 0xce, 0x6a),
            overlay_stashed_badge: color::rgb(0xe0, 0xaf, 0x68),
            attention_badge: color::rgb(0xdb, 0x4b, 0x4b),
            overlay_more_indicator: color::rgb(0xe0, 0xaf, 0x68),
            prompt_search_fg: color::rgb(0xe0, 0xaf, 0x68), // warm yellow
            prompt_rename_fg: color::rgb(0x9e, 0xce, 0x6a), // green
            selection_bg: color::rgb(0x28, 0x34, 0x57),
            selection_fg: color::rgb(255, 255, 255),
        }
    }

    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_lowercase().as_str() {
            "oled" | "oled-black" | "black-oled" | "black" => Some(Self::oled_black()),
            "light" | "white" | "github-light" => Some(Self::light()),
            "tokyo-night" | "tokyonight" => Some(Self::tokyo_night()),
            "catppuccin" | "catppuccin-mocha" => Some(Self::catppuccin_mocha()),
            "gruvbox" | "gruvbox-dark" => Some(Self::gruvbox()),
            "nord" => Some(Self::nord()),
            "ansi" | "default" | "transparent" => Some(Self::ansi_default()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_toml_hex_overrides_update_tab_colors() {
        let mut theme = Theme::tokyo_night();
        theme.apply_overrides_from_toml(
            "tab_active_bg = \"#112233\"\ntab_inactive_bg = '#445566'\ntab_bar_bg = \"default\"\n",
        );
        assert_eq!(theme.tab_active_bg, color::rgb(0x11, 0x22, 0x33));
        assert_eq!(theme.tab_inactive_bg, color::rgb(0x44, 0x55, 0x66));
        assert_eq!(theme.tab_bar_bg, color::DEFAULT_BG);
    }
}
