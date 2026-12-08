use crate::term::pen::color;
use std::path::PathBuf;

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
