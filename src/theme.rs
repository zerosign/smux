use crate::pen::color;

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
    pub tab_active_fg: u32,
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
    pub overlay_more_indicator: u32,

    // Copy-Mode Selection
    pub selection_bg: u32,
    pub selection_fg: u32,
}

impl Default for Theme {
    fn default() -> Self {
        Self::tokyo_night()
    }
}

impl Theme {
    /// TokyoNight Dark Palette (Default smux aesthetic)
    pub fn tokyo_night() -> Self {
        Self {
            name: "tokyo-night",
            border_active: 0xC0CAF5FF,   // Silver/Blue (#c0caf5)
            border_inactive: 0x3B4261FF, // Dark blue-gray (#3b4261)
            tab_bar_bg: color::DEFAULT_BG,
            tab_active_fg: 0xFFFFFFFF,
            tab_inactive_fg: 0x888888FF,
            tab_bullet: 0x8AE234FF,      // Vibrant green (#8ae234)
            tab_session_idx: 0x888888FF,
            overlay_border: 0xC0CAF5FF,
            overlay_bg: 0x16161EFF,          // TokyoNight dark (#16161e)
            overlay_inner_bg: 0x16161EFF,
            overlay_selected_bg: 0x283457FF, // Selection blue (#283457)
            overlay_title: 0x7DCFFFFF,       // Cyan (#7dcfff)
            overlay_shortcuts: 0xA9B1D6FF,   // Gray (#a9b1d6)
            overlay_detail: 0x565F89FF,      // Muted (#565f89)
            overlay_detail_selected: 0xBB9AF7FF, // Light purple (#bb9af7)
            overlay_active_badge: 0x9ECE6AFF,    // Green (#9ece6a)
            overlay_stashed_badge: 0xE0AF68FF,   // Warm orange/yellow (#e0af68)
            overlay_more_indicator: 0xE0AF68FF,
            selection_bg: 0x283457FF,
            selection_fg: 0xFFFFFFFF,
        }
    }

    /// Catppuccin Mocha Palette
    pub fn catppuccin_mocha() -> Self {
        Self {
            name: "catppuccin-mocha",
            border_active: 0x89B4FAFF,   // Blue (#89b4fa)
            border_inactive: 0x45475AFF, // Surface1 (#45475a)
            tab_bar_bg: color::DEFAULT_BG,
            tab_active_fg: 0xCDD6F4FF,   // Text (#cdd6f4)
            tab_inactive_fg: 0x6C7086FF, // Overlay0 (#6c7086)
            tab_bullet: 0xA6E3A1FF,      // Green (#a6e3a1)
            tab_session_idx: 0x7F849CFF, // Subtext1 (#7f849c)
            overlay_border: 0x89B4FAFF,
            overlay_bg: 0x1E1E2EFF,          // Base (#1e1e2e)
            overlay_inner_bg: 0x1E1E2EFF,
            overlay_selected_bg: 0x313244FF, // Surface0 (#313244)
            overlay_title: 0x89DCEBFF,       // Sky (#89dceb)
            overlay_shortcuts: 0xA6ADC8FF,   // Subtext0 (#a6adc8)
            overlay_detail: 0x585B70FF,      // Surface2 (#585b70)
            overlay_detail_selected: 0xCBA6F7FF, // Mauve (#cba6f7)
            overlay_active_badge: 0xA6E3A1FF,    // Green (#a6e3a1)
            overlay_stashed_badge: 0xF9E2AFFF,   // Yellow (#f9e2af)
            overlay_more_indicator: 0xF9E2AFFF,
            selection_bg: 0x45475AFF,
            selection_fg: 0xF5E0DCFF,
        }
    }

    /// Gruvbox Dark Palette
    pub fn gruvbox() -> Self {
        Self {
            name: "gruvbox-dark",
            border_active: 0xEBDBB2FF,   // Light0 (#ebdbb2)
            border_inactive: 0x504945FF, // Dark2 (#504945)
            tab_bar_bg: color::DEFAULT_BG,
            tab_active_fg: 0xFBF1C7FF,   // Light0_hard (#fbf1c7)
            tab_inactive_fg: 0x928374FF, // Gray (#928374)
            tab_bullet: 0xB8BB26FF,      // Bright Green (#b8bb26)
            tab_session_idx: 0xA89984FF, // Gray light (#a89984)
            overlay_border: 0xD5C4A1FF,
            overlay_bg: 0x282828FF,          // Dark0 (#282828)
            overlay_inner_bg: 0x282828FF,
            overlay_selected_bg: 0x3C3836FF, // Dark1 (#3c3836)
            overlay_title: 0x83A598FF,       // Bright Blue (#83a598)
            overlay_shortcuts: 0xBDAE93FF,   // Light4 (#bdae93)
            overlay_detail: 0x7C6F64FF,      // Dark4 (#7c6f64)
            overlay_detail_selected: 0xD3869BFF, // Bright Purple (#d3869b)
            overlay_active_badge: 0xB8BB26FF,    // Bright Green (#b8bb26)
            overlay_stashed_badge: 0xFABD2FFF,   // Bright Yellow (#fabd2f)
            overlay_more_indicator: 0xFABD2FFF,
            selection_bg: 0x504945FF,
            selection_fg: 0xFBF1C7FF,
        }
    }

    /// Nord Palette
    pub fn nord() -> Self {
        Self {
            name: "nord",
            border_active: 0x88C0D0FF,   // Frost Blue (#88c0d0)
            border_inactive: 0x4C566AFF, // Polar Night (#4c566a)
            tab_bar_bg: color::DEFAULT_BG,
            tab_active_fg: 0xECEFF4FF,   // Snow Storm (#eceff4)
            tab_inactive_fg: 0x4C566AFF,
            tab_bullet: 0xA3BE8CFF,      // Aurora Green (#a3be8c)
            tab_session_idx: 0xD8DEE9FF,
            overlay_border: 0x88C0D0FF,
            overlay_bg: 0x2E3440FF,          // Polar Night (#2e3440)
            overlay_inner_bg: 0x2E3440FF,
            overlay_selected_bg: 0x434C5EFF, // Polar Night (#434c5e)
            overlay_title: 0x81A1C1FF,       // Frost (#81a1c1)
            overlay_shortcuts: 0xD8DEE9FF,
            overlay_detail: 0x4C566AFF,
            overlay_detail_selected: 0xB48EADFF, // Aurora Purple (#b48ead)
            overlay_active_badge: 0xA3BE8CFF,    // Aurora Green (#a3be8c)
            overlay_stashed_badge: 0xEBCB8BFF,   // Aurora Yellow (#ebcb8b)
            overlay_more_indicator: 0xEBCB8BFF,
            selection_bg: 0x4C566AFF,
            selection_fg: 0xECEFF4FF,
        }
    }

    /// Terminal / ANSI Default (Transparent Background, Native Terminal Palette)
    pub fn ansi_default() -> Self {
        Self {
            name: "ansi-default",
            border_active: color::ansi(7),   // ANSI White / Default
            border_inactive: color::ansi(8), // ANSI Bright Black / Dim
            tab_bar_bg: color::DEFAULT_BG,
            tab_active_fg: color::DEFAULT_FG,
            tab_inactive_fg: color::ansi(8),
            tab_bullet: color::ansi(2),      // ANSI Green
            tab_session_idx: color::ansi(8),
            overlay_border: color::ansi(6),  // ANSI Cyan
            overlay_bg: color::DEFAULT_BG,
            overlay_inner_bg: color::DEFAULT_BG,
            overlay_selected_bg: color::ansi(4), // ANSI Blue
            overlay_title: color::ansi(6),       // ANSI Cyan
            overlay_shortcuts: color::ansi(7),
            overlay_detail: color::ansi(8),
            overlay_detail_selected: color::ansi(5), // ANSI Magenta
            overlay_active_badge: color::ansi(2),    // ANSI Green
            overlay_stashed_badge: color::ansi(3),   // ANSI Yellow
            overlay_more_indicator: color::ansi(3),
            selection_bg: color::ansi(4),
            selection_fg: color::DEFAULT_FG,
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_lowercase().as_str() {
            "tokyo-night" | "tokyonight" => Some(Self::tokyo_night()),
            "catppuccin" | "catppuccin-mocha" => Some(Self::catppuccin_mocha()),
            "gruvbox" | "gruvbox-dark" => Some(Self::gruvbox()),
            "nord" => Some(Self::nord()),
            "ansi" | "default" => Some(Self::ansi_default()),
            _ => None,
        }
    }
}
