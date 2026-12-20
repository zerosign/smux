use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::input::bindings::{KeyEngine, KeybindsFile, SettingsFile};
use crate::ui::scheduler::PerformanceConfig;
use crate::ui::tabbar::TabBarPosition;
use crate::ui::theme::{Theme, ThemeOverrides};

/// Runtime bell forwarding policy for attention signals.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BellMode {
    /// Forward raw BEL while watching the active pane; badge inactive tabs.
    #[default]
    Watch,
    /// Suppress raw host BEL forwarding while keeping inactive tab badges.
    BadgeOnly,
    /// Ignore bell signals completely.
    Off,
}

/// Runtime enable/disable flags parsed from `[features]` in `smux.toml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct FeaturePolicy {
    bell: BellMode,
    notifications: bool,
    osc_7501: bool,
    sixel: bool,
    kitty_graphics: bool,
    mouse: bool,
    copy_mode: bool,
    bracketed_paste: bool,
}

impl Default for FeaturePolicy {
    fn default() -> Self {
        Self {
            bell: BellMode::Watch,
            notifications: true,
            osc_7501: true,
            sixel: true,
            kitty_graphics: true,
            mouse: true,
            copy_mode: true,
            bracketed_paste: true,
        }
    }
}

impl FeaturePolicy {
    #[inline]
    #[must_use]
    pub const fn bell(&self) -> BellMode {
        self.bell
    }

    #[inline]
    #[must_use]
    pub const fn notifications(&self) -> bool {
        self.notifications
    }

    #[inline]
    #[must_use]
    pub const fn osc_7501(&self) -> bool {
        self.osc_7501
    }

    #[inline]
    #[must_use]
    pub const fn sixel(&self) -> bool {
        self.sixel
    }

    #[inline]
    #[must_use]
    pub const fn kitty_graphics(&self) -> bool {
        self.kitty_graphics
    }

    #[inline]
    #[must_use]
    pub const fn mouse(&self) -> bool {
        self.mouse
    }

    #[inline]
    #[must_use]
    pub const fn copy_mode(&self) -> bool {
        self.copy_mode
    }

    #[inline]
    #[must_use]
    pub const fn bracketed_paste(&self) -> bool {
        self.bracketed_paste
    }
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct RawConfigFile {
    theme: Option<ThemeField>,
    #[serde(alias = "tab-bar-position")]
    tab_bar_position: Option<String>,
    oled_menu: Option<BoolOrString>,
    oled: Option<BoolOrString>,
    menu_bg: Option<String>,
    menu_color: Option<String>,
    #[serde(flatten)]
    flat_colors: ThemeOverrides,
    ui: UiSection,
    performance: Option<PerformanceConfig>,
    features: FeaturePolicy,
    settings: SettingsFile,
    keys: BTreeMap<String, String>,
}

#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct UiSection {
    tab_bar_position: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum ThemeField {
    Name(String),
    Table(Box<ThemeTable>),
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct ThemeTable {
    name: Option<String>,
    oled_menu: Option<bool>,
    #[serde(flatten)]
    colors: ThemeOverrides,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum BoolOrString {
    Bool(bool),
    Str(String),
}

impl BoolOrString {
    fn is_oled(&self) -> bool {
        match self {
            Self::Bool(b) => *b,
            Self::Str(s) => matches!(s.as_str(), "true" | "1" | "oled" | "black"),
        }
    }
}

/// Consolidated runtime configuration loaded once at startup and injected into
/// `Session` and its subsystem owners.
pub struct Config {
    theme: Theme,
    tab_bar_position: TabBarPosition,
    performance: PerformanceConfig,
    keys: KeyEngine,
    features: FeaturePolicy,
    warnings: Vec<String>,
}

impl Config {
    /// Resolves `$XDG_CONFIG_HOME/smux` or `$HOME/.config/smux`.
    #[must_use]
    pub fn dir() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("smux"))
    }

    /// Loads `smux.toml` (or legacy `config.toml`), layers optional `keybinds.toml`,
    /// and applies `$SMUX_THEME`, `$SMUX_TAB_BAR`, and `foot.ini` theme detection.
    #[must_use]
    pub fn load() -> Self {
        let dir = Self::dir();
        let main_toml = dir.as_ref().and_then(|d| {
            ["smux.toml", "config.toml"]
                .into_iter()
                .find_map(|name| std::fs::read_to_string(d.join(name)).ok())
        });
        let keybinds_toml = dir
            .as_ref()
            .and_then(|d| std::fs::read_to_string(d.join("keybinds.toml")).ok());

        let env_theme = std::env::var("SMUX_THEME").ok();
        let env_tab_bar = std::env::var("SMUX_TAB_BAR").ok();
        let foot_light = detect_foot_light_mode();

        Self::build(
            main_toml.as_deref(),
            keybinds_toml.as_deref(),
            env_theme.as_deref(),
            env_tab_bar.as_deref(),
            foot_light,
        )
    }

    /// Pure deterministic parser for in-memory tests and custom callers.
    #[must_use]
    pub fn from_toml(main_toml: Option<&str>, keybinds_toml: Option<&str>) -> Self {
        Self::build(main_toml, keybinds_toml, None, None, false)
    }

    fn build(
        main_toml: Option<&str>,
        keybinds_toml: Option<&str>,
        env_theme: Option<&str>,
        env_tab_bar: Option<&str>,
        foot_light: bool,
    ) -> Self {
        let mut warnings = Vec::new();
        let raw: RawConfigFile = match main_toml {
            Some(text) => match toml::from_str(text) {
                Ok(parsed) => parsed,
                Err(e) => {
                    warnings.push(format!("smux.toml: invalid TOML, using defaults: {e}"));
                    RawConfigFile::default()
                }
            },
            None => RawConfigFile::default(),
        };

        let kb_file: Option<KeybindsFile> = match keybinds_toml {
            Some(text) => match toml::from_str(text) {
                Ok(parsed) => Some(parsed),
                Err(e) => {
                    warnings.push(format!("keybinds.toml: invalid TOML, ignored: {e}"));
                    None
                }
            },
            None => None,
        };

        let mut theme = resolve_theme(&raw, env_theme, foot_light);
        theme.apply_overrides(&raw.flat_colors);
        if let Some(ThemeField::Table(tbl)) = &raw.theme {
            theme.apply_overrides(&tbl.colors);
            if tbl.oled_menu == Some(true) {
                theme.apply_oled_menu();
            }
        }
        if has_oled_menu(&raw) {
            theme.apply_oled_menu();
        }

        let tab_bar_position = env_tab_bar
            .and_then(TabBarPosition::parse)
            .or_else(|| {
                raw.ui
                    .tab_bar_position
                    .as_deref()
                    .or(raw.tab_bar_position.as_deref())
                    .and_then(TabBarPosition::parse)
            })
            .unwrap_or(TabBarPosition::Bottom);

        let mut settings = raw.settings;
        let mut keys = raw.keys;
        let mut performance = raw.performance.unwrap_or_default();

        if let Some(kb) = kb_file {
            if kb.settings.resize_step.is_some() {
                settings.resize_step = kb.settings.resize_step;
            }
            settings.unbind.extend(kb.settings.unbind);
            keys.extend(kb.keys);
            if let Some(perf) = kb.performance {
                performance = perf;
            }
        }

        let performance = performance.clamped();
        let (key_engine, kb_warnings) = KeyEngine::build_from_parts(&settings, &keys);
        warnings.extend(kb_warnings);

        Self {
            theme,
            tab_bar_position,
            performance,
            keys: key_engine,
            features: raw.features,
            warnings,
        }
    }

    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    #[inline]
    #[must_use]
    pub const fn theme(&self) -> &Theme {
        &self.theme
    }

    #[inline]
    #[must_use]
    pub const fn tab_bar_position(&self) -> TabBarPosition {
        self.tab_bar_position
    }

    #[inline]
    #[must_use]
    pub const fn performance(&self) -> PerformanceConfig {
        self.performance
    }

    #[inline]
    #[must_use]
    pub const fn features(&self) -> FeaturePolicy {
        self.features
    }

    #[must_use]
    pub fn take_parts(
        self,
    ) -> (
        Theme,
        TabBarPosition,
        PerformanceConfig,
        KeyEngine,
        FeaturePolicy,
    ) {
        (
            self.theme,
            self.tab_bar_position,
            self.performance,
            self.keys,
            self.features,
        )
    }
}

fn resolve_theme(raw: &RawConfigFile, env_theme: Option<&str>, foot_light: bool) -> Theme {
    let cfg_name = match &raw.theme {
        Some(ThemeField::Name(name)) if !name.is_empty() => Some(name.as_str()),
        Some(ThemeField::Table(tbl)) => tbl.name.as_deref().filter(|n| !n.is_empty()),
        _ => None,
    };
    if let Some(name) = env_theme.filter(|s| !s.is_empty()) {
        Theme::from_name(name).unwrap_or_else(Theme::tokyo_night)
    } else if let Some(name) = cfg_name {
        Theme::from_name(name).unwrap_or_else(Theme::tokyo_night)
    } else if foot_light {
        Theme::light()
    } else {
        Theme::tokyo_night()
    }
}

fn has_oled_menu(raw: &RawConfigFile) -> bool {
    raw.oled_menu.as_ref().is_some_and(BoolOrString::is_oled)
        || raw.oled.as_ref().is_some_and(BoolOrString::is_oled)
        || raw
            .menu_bg
            .as_deref()
            .or(raw.menu_color.as_deref())
            .is_some_and(|v| matches!(v, "oled" | "black" | "#000000"))
}

fn detect_foot_light_mode() -> bool {
    let foot_path = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|base| base.join("foot").join("foot.ini"));
    let Some(path) = foot_path else {
        return false;
    };
    let Ok(content) = std::fs::read_to_string(path) else {
        return false;
    };
    content.lines().any(|line| {
        let trimmed = line.trim();
        let Some((k, v)) = trimmed.split_once('=') else {
            return false;
        };
        k.trim() == "initial-color-theme"
            && v.trim()
                .trim_matches(['"', '\''])
                .trim()
                .eq_ignore_ascii_case("light")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_unified_smux_toml_and_features() {
        let main = r##"
theme = "nord"
tab_bar_position = "top"
tab_active_bg = "#112233"

[performance]
batch-debounce-ms = 4
max-pty-reads-per-tick = 128

[features]
bell = "badge-only"
notifications = false
sixel = false
mouse = false
"##;
        let kb = r#"
[settings]
resize-step = 9

[keys]
"C-b q" = "detach"
"#;
        let cfg = Config::from_toml(Some(main), Some(kb));
        assert!(cfg.warnings().is_empty(), "warnings: {:?}", cfg.warnings());
        assert_eq!(cfg.theme().name, "nord");
        assert_eq!(
            cfg.theme().tab_active_bg,
            crate::term::pen::color::rgb(0x11, 0x22, 0x33)
        );
        assert_eq!(cfg.tab_bar_position(), TabBarPosition::Top);
        assert_eq!(cfg.performance().batch_debounce_ms, 4);
        assert_eq!(cfg.performance().max_pty_reads_per_tick, 64);
        assert_eq!(cfg.features().bell(), BellMode::BadgeOnly);
        assert!(!cfg.features().notifications());
        assert!(!cfg.features().sixel());
        assert!(!cfg.features().mouse());
        assert!(cfg.features().copy_mode());
    }

    #[test]
    fn invalid_toml_warns_and_keeps_defaults() {
        let cfg = Config::from_toml(Some("theme = [broken"), Some("keys = {nope"));
        assert_eq!(cfg.warnings().len(), 2);
        assert_eq!(cfg.theme().name, "tokyo-night");
        assert_eq!(cfg.tab_bar_position(), TabBarPosition::Bottom);
        assert_eq!(cfg.features(), FeaturePolicy::default());
    }
}
