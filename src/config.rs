use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};

use rustix::fs::inotify;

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
        xdg_config_base().map(|base| base.join("smux"))
    }

    /// Config file paths watched for live hot-reload (`smux.toml`, `config.toml`,
    /// `keybinds.toml`, and `foot/foot.ini`).
    #[must_use]
    pub fn watch_targets() -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Some(dir) = Self::dir() {
            out.push(dir.join("smux.toml"));
            out.push(dir.join("config.toml"));
            out.push(dir.join("keybinds.toml"));
        }
        if let Some(base) = xdg_config_base() {
            out.push(base.join("foot").join("foot.ini"));
        }
        out
    }

    /// Loads `smux.toml` (or legacy `config.toml`), layers optional `keybinds.toml`,
    /// and applies `$SMUX_THEME`, `$SMUX_TAB_BAR`, and `foot.ini` theme detection.
    #[must_use]
    pub fn load() -> Self {
        Self::load_with_status().0
    }

    /// Loads config for hot-reload, returning `Err` if any present config file has
    /// invalid TOML syntax so callers can preserve the previous live config.
    ///
    /// # Errors
    /// Returns parse warnings if `smux.toml`/`config.toml` or `keybinds.toml` fails to parse.
    pub fn try_load() -> Result<Self, Vec<String>> {
        let (cfg, toml_err) = Self::load_with_status();
        if toml_err {
            Err(cfg.warnings)
        } else {
            Ok(cfg)
        }
    }

    fn load_with_status() -> (Self, bool) {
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
        Self::build(main_toml, keybinds_toml, None, None, false).0
    }

    fn build(
        main_toml: Option<&str>,
        keybinds_toml: Option<&str>,
        env_theme: Option<&str>,
        env_tab_bar: Option<&str>,
        foot_light: bool,
    ) -> (Self, bool) {
        let mut warnings = Vec::new();
        let mut has_toml_error = false;
        let raw: RawConfigFile = match main_toml {
            Some(text) => match toml::from_str(text) {
                Ok(parsed) => parsed,
                Err(e) => {
                    has_toml_error = true;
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
                    has_toml_error = true;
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

        (
            Self {
                theme,
                tab_bar_position,
                performance,
                keys: key_engine,
                features: raw.features,
                warnings,
            },
            has_toml_error,
        )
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

fn xdg_config_base() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
}

fn detect_foot_light_mode() -> bool {
    let Some(path) = xdg_config_base().map(|base| base.join("foot").join("foot.ini")) else {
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

/// Non-blocking `inotify` watcher state for config files and their symlink targets.
///
/// Watches parent directories (`CLOSE_WRITE | MOVED_TO | CREATE | DELETE`) rather
/// than bare file inodes so atomic editor saves (`temp -> rename`) and symlinked
/// dotfiles reload reliably with zero polling when idle.
pub struct ConfigWatcher {
    targets: Vec<PathBuf>,
    watches: HashMap<i32, HashSet<OsString>>,
}

impl ConfigWatcher {
    /// Creates an `inotify` fd and watcher over `targets` (plus any symlink target dirs).
    #[must_use]
    pub fn open(targets: Vec<PathBuf>) -> Option<(OwnedFd, Self)> {
        let fd = inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC)
            .ok()?;
        let mut watcher = Self {
            targets,
            watches: HashMap::new(),
        };
        watcher.sync_watches(fd.as_fd());
        (!watcher.watches.is_empty()).then_some((fd, watcher))
    }

    /// Refreshes watched directories for both configured paths and resolved symlinks.
    pub fn sync_watches(&mut self, fd: BorrowedFd<'_>) {
        let mut desired: HashMap<PathBuf, HashSet<OsString>> = HashMap::new();
        for path in &self.targets {
            Self::insert_watch_pair(&mut desired, path);
            if let Ok(resolved) = std::fs::canonicalize(path)
                && resolved != *path
            {
                Self::insert_watch_pair(&mut desired, &resolved);
            }
        }

        let flags = inotify::WatchFlags::CLOSE_WRITE
            | inotify::WatchFlags::MOVED_TO
            | inotify::WatchFlags::CREATE
            | inotify::WatchFlags::DELETE
            | inotify::WatchFlags::MOVE_SELF
            | inotify::WatchFlags::DELETE_SELF;

        let mut next_watches: HashMap<i32, HashSet<OsString>> = HashMap::new();
        for (dir, names) in desired {
            let watch_dir = std::fs::canonicalize(&dir).unwrap_or(dir);
            if let Ok(wd) = inotify::add_watch(fd, &watch_dir, flags) {
                next_watches.entry(wd).or_default().extend(names);
            }
        }
        for &old_wd in self.watches.keys() {
            if !next_watches.contains_key(&old_wd) {
                let _ = inotify::remove_watch(fd, old_wd);
            }
        }
        self.watches = next_watches;
    }

    fn insert_watch_pair(map: &mut HashMap<PathBuf, HashSet<OsString>>, path: &Path) {
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            map.entry(parent.to_path_buf())
                .or_default()
                .insert(name.to_os_string());
        }
    }

    /// Drains all pending `inotify` events and reports whether any watched target changed.
    pub fn poll_changed(&mut self, fd: BorrowedFd<'_>) -> bool {
        use std::os::unix::ffi::OsStrExt;

        let mut changed = false;
        let mut resync = false;
        let mut buf = [MaybeUninit::uninit(); 512];
        let mut reader = inotify::Reader::new(fd, &mut buf);

        loop {
            let ev = match reader.next() {
                Ok(ev) => ev,
                Err(rustix::io::Errno::WOULDBLOCK) | Err(_) => break,
            };
            let flags = ev.events();
            if flags.intersects(
                inotify::ReadFlags::IGNORED
                    | inotify::ReadFlags::DELETE_SELF
                    | inotify::ReadFlags::MOVE_SELF,
            ) {
                resync = true;
            }
            let Some(names) = self.watches.get(&ev.wd()) else {
                continue;
            };
            let matched = ev.file_name().is_some_and(|cstr| {
                let os = std::ffi::OsStr::from_bytes(cstr.to_bytes());
                names.contains(os)
            });
            if matched {
                changed = true;
                if flags.intersects(
                    inotify::ReadFlags::CREATE
                        | inotify::ReadFlags::MOVED_TO
                        | inotify::ReadFlags::DELETE,
                ) {
                    resync = true;
                }
            }
        }

        if resync {
            self.sync_watches(fd);
        }
        changed
    }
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
        let (cfg, has_err) = Config::build(Some("theme = [broken"), Some("keys = {nope"), None, None, false);
        assert!(has_err);
        assert_eq!(cfg.warnings().len(), 2);
        assert_eq!(cfg.theme().name, "tokyo-night");
        assert_eq!(cfg.tab_bar_position(), TabBarPosition::Bottom);
        assert_eq!(cfg.features(), FeaturePolicy::default());
    }

    #[test]
    fn watcher_detects_atomic_save_and_symlink_target_edits() {
        let base = std::env::temp_dir().join(format!("smux_cfg_watch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let cfg_dir = base.join("cfg");
        let dotfiles_dir = base.join("dotfiles");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&dotfiles_dir).unwrap();

        let target_a = dotfiles_dir.join("a.toml");
        let target_b = dotfiles_dir.join("b.toml");
        std::fs::write(&target_a, "theme = \"dark\"\n").unwrap();
        std::fs::write(&target_b, "theme = \"light\"\n").unwrap();

        let link = cfg_dir.join("smux.toml");
        std::os::unix::fs::symlink(&target_a, &link).unwrap();

        let (fd, mut watcher) =
            ConfigWatcher::open(vec![link.clone()]).expect("watcher initialized");

        // Unrelated file in same dir is ignored.
        std::fs::write(cfg_dir.join("other.txt"), "x").unwrap();
        assert!(!watcher.poll_changed(fd.as_fd()));

        // Atomic write+rename on symlink target fires reload.
        let tmp = dotfiles_dir.join(".a.toml.tmp");
        std::fs::write(&tmp, "theme = \"nord\"\n").unwrap();
        std::fs::rename(&tmp, &target_a).unwrap();
        assert!(watcher.poll_changed(fd.as_fd()));

        // Repointing the symlink fires reload and starts watching the new target.
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&target_b, &link).unwrap();
        assert!(watcher.poll_changed(fd.as_fd()));

        std::fs::write(&target_b, "theme = \"gruvbox\"\n").unwrap();
        assert!(watcher.poll_changed(fd.as_fd()));

        let _ = std::fs::remove_dir_all(&base);
    }
}
