# Plan 04: Unified Config Loader & Runtime Feature Policies

## Problem Today

Configuration parsing and file discovery are split inconsistently across 4 modules:

1. **`src/input/bindings.rs`**: loads `$XDG_CONFIG_HOME/smux/keybinds.toml` (falling back to `$HOME/.config/smux/keybinds.toml`) using the `toml` crate (`serde`).
2. **`src/ui/scheduler.rs`**: defines `#[derive(serde::Deserialize)] pub struct PerformanceConfig` for `[performance]`.
3. **`src/ui/theme.rs`**: `Theme::read_config_file()` reads `$HOME/.config/smux/{smux.toml,config.toml}` (ignoring `$XDG_CONFIG_HOME`) and uses a hand-rolled `Theme::parse_kv` line scanner.
4. **`src/ui/tabbar.rs`**: `TabBarPosition::from_env_or_config()` reuses `Theme::read_config_file()` and `Theme::parse_kv` for `tab_bar_position`.

Because each subsystem parses independently, there is **no central place for runtime feature flags** or config hot-reloading.

---

## Proposed Design

### 1. Add `src/config.rs` (Single Config Document + XDG Loader)
- Resolve one config path via `$XDG_CONFIG_HOME/smux/smux.toml` (plus optional legacy fallback to `config.toml` / `keybinds.toml` layered cleanly for backward compatibility).
- Deserialize one top-level `Config` (`SmuxConfig`) with `serde` + `toml` (`Cargo.toml` already includes both), keeping its fields private and exposing read-only accessors (`load()`, `theme()`, `ui()`, `performance()`, `features()`, `keys()`):
  ```rust
  #[derive(Default, serde::Deserialize)]
  #[serde(default, rename_all = "kebab-case")]
  pub struct Config {
      theme: ThemeConfig,
      ui: UiConfig,               // tab_bar_position, etc.
      performance: PerformanceConfig,
      features: FeaturePolicy,    // runtime toggles!
      settings: KeySettings,      // resize_step, unbind
      keys: BTreeMap<String, String>,
  }
  ```
- Retire `Theme::parse_kv` / duplicate path lookups across `theme.rs`, `tabbar.rs`, and `bindings.rs`.

### 2. Typed Runtime `FeaturePolicy`
Give each toggleable subsystem a clean runtime policy injected at `Session::new` (and updatable at runtime via IPC/reload):
- `attention`: `bell_policy` (`Auto | ForwardOnly | BadgeOnly | Off`), `notifications: bool`, `osc_7501: bool`
- `pixels`: `sixel: bool`, `kitty_graphics: bool` (e.g. disable over slow SSH links)
- `mouse: bool`
- `bracketed_paste: bool`
- `copy_mode: bool`

Callers still call normal methods on feature owners; each owner enforces its own policy at entry (`if !self.policy.notifications { ... }`) without sprinkling booleans across `session.rs` or `render.rs`.

---

## Verification Checklist
- Single config/XDG path helper across the codebase.
- Existing `keybinds.toml` and `smux.toml` tests continue to pass (backwards-compatible fallback tested).
- Runtime disabling a feature cleanly suppresses emission/capture without leaking memory in queues or latches.
