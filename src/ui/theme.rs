use crate::term::pen::color;

/// Unified visual theme palette across all smux UI components
/// (split dividers, tab bar, selection highlighting, and choose-tree modal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
        Self::tokyo_night()
    }
}

/// Optional hex/`"default"` color overrides parsed cleanly from `[theme]` or root TOML.
#[derive(Default, serde::Deserialize)]
#[serde(default)]
pub struct ThemeOverrides {
    tab_bar_bg: Option<String>,
    tab_active_bg: Option<String>,
    tab_active_fg: Option<String>,
    tab_inactive_bg: Option<String>,
    tab_inactive_fg: Option<String>,
    tab_bullet: Option<String>,
    border_active: Option<String>,
    border_inactive: Option<String>,
    attention_badge: Option<String>,
}

impl Theme {
    /// Parses a color string (`#RRGGBB`, `RRGGBB`, or `"default"`).
    #[must_use]
    pub fn parse_color(val: &str) -> Option<u32> {
        let s = val.trim().trim_matches(['"', '\'']).trim();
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

    pub fn apply_oled_menu(&mut self) {
        self.overlay_bg = color::rgb(0, 0, 0);
        self.overlay_inner_bg = color::rgb(0, 0, 0);
        self.overlay_border = color::rgb(0x44, 0x44, 0x55);
    }

    pub fn apply_overrides(&mut self, ov: &ThemeOverrides) {
        let slots = [
            (&ov.tab_bar_bg, &mut self.tab_bar_bg),
            (&ov.tab_active_bg, &mut self.tab_active_bg),
            (&ov.tab_active_fg, &mut self.tab_active_fg),
            (&ov.tab_inactive_bg, &mut self.tab_inactive_bg),
            (&ov.tab_inactive_fg, &mut self.tab_inactive_fg),
            (&ov.tab_bullet, &mut self.tab_bullet),
            (&ov.border_active, &mut self.border_active),
            (&ov.border_inactive, &mut self.border_inactive),
            (&ov.attention_badge, &mut self.attention_badge),
        ];
        for (raw, target) in slots {
            if let Some(val) = raw.as_deref().and_then(Self::parse_color) {
                *target = val;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn apply_overrides_from_toml(&mut self, content: &str) {
        if let Ok(ov) = toml::from_str::<ThemeOverrides>(content) {
            self.apply_overrides(&ov);
        }
    }

    /// `TokyoNight` Dark Palette (Default smux aesthetic)
    #[must_use]
    pub const fn tokyo_night() -> Self {
        super::builtin::TOKYO_NIGHT
    }

    /// Catppuccin Mocha Palette
    #[must_use]
    pub const fn catppuccin_mocha() -> Self {
        super::builtin::CATPPUCCIN_MOCHA
    }

    /// Gruvbox Dark Palette
    #[must_use]
    pub const fn gruvbox() -> Self {
        super::builtin::GRUVBOX
    }

    /// Nord Palette
    #[must_use]
    pub const fn nord() -> Self {
        super::builtin::NORD
    }

    /// Terminal / ANSI Default (Transparent Background, Native Terminal Palette)
    #[must_use]
    pub const fn ansi_default() -> Self {
        super::builtin::ANSI_DEFAULT
    }

    /// Light Theme Palette (Matches light terminal themes, e.g. Foot colors-light / GitHub Light)
    #[must_use]
    pub const fn light() -> Self {
        super::builtin::LIGHT
    }

    /// True OLED Black Palette (#000000 background for choose-tree modal, tab bar, and borders)
    #[must_use]
    pub const fn oled_black() -> Self {
        super::builtin::OLED_BLACK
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
