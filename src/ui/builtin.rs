use crate::term::pen::color;
use crate::ui::theme::Theme;

/// `TokyoNight` Dark Palette (Default smux aesthetic)
pub const TOKYO_NIGHT: Theme = Theme {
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
};

/// Catppuccin Mocha Palette
pub const CATPPUCCIN_MOCHA: Theme = Theme {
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
};

/// Gruvbox Dark Palette
pub const GRUVBOX: Theme = Theme {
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
};

/// Nord Palette
pub const NORD: Theme = Theme {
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
};

/// Terminal / ANSI Default (Transparent Background, Native Terminal Palette)
pub const ANSI_DEFAULT: Theme = Theme {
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
};

/// Light Theme Palette (Matches light terminal themes, e.g. Foot colors-light / GitHub Light)
pub const LIGHT: Theme = Theme {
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
};

/// True OLED Black Palette (#000000 background for choose-tree modal, tab bar, and borders)
pub const OLED_BLACK: Theme = Theme {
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
};
