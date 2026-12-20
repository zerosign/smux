# Plan 06: `vte/mod.rs` Protocol Split & Modal Overlay Interface

## Problem Today

1. **`src/vte/mod.rs` (~62 KB / ~1700 lines)**:
   - Mixes `Grid` / `Terminal` core lifecycle with every CSI sequence, OSC sequence (`0/2`, `7`, `8`, `9`, `10/11`, `22`, `52`, `99`, `133`, `777`, `7501`), ESC sequences, scrolling, and line wrapping inside one huge `impl` file.
   - By contrast, `src/vte/dcs_apc.rs` already shows a much cleaner pattern: a tiny borrowed handler struct (`DcsApcHandler<'a>`) owning one protocol family (~150 lines).
2. **Modal overlays in `mux`**:
   - `InteractionMode` on `Session` handles `Normal`, `DraggingSplit`, `SelectingText`, `Switcher(PaneSwitcher)`, and `RenamingTab(String)`, while `Pane` separately owns `copy_mode: Option<CopyModeState>`.
   - Key routing (`mux/input.rs`), mouse routing, and rendering (`mux/render.rs`) each manually match on these modes in separate functions.

---

## Proposed Design

### 1. Split `src/vte/mod.rs` by Protocol Family (Keeping `Grid` Small)
- `src/vte/grid.rs` (or `mod.rs`): `Grid` struct, cell writes, wrap/scroll/damage helpers, `Perform` entry point (~300–400 lines).
- `src/vte/csi.rs`: `Csi<'a>` borrowed handler (parallel to `dcs_apc.rs`) handling cursor movement, erase, scroll regions, SGR/mode forwarding, queries (`DSR`, `CPR`, `DECRQM`).
- `src/vte/osc.rs`: `Osc<'a>` handling clipboard (`OSC 52`), titles/CWD (`OSC 0/2/7`), notifications (`OSC 9/99`), hyperlinks (`OSC 8`), colors (`OSC 10/11`), pointer (`OSC 22`), and `OSC 7501`.

**Why borrowed handlers (`'a`) + opt-in capability traits work better than massive `&mut Grid` methods**:
- Each handler explicitly lists the small slice of `Grid` fields it needs (`screen`, `cursor`, `host`, `viewport`), keeping borrow scopes obvious and shrinking `mod.rs` so each subsystem fits on one screen.
- Secondary capabilities on large structs (`Grid`, `Pane`, `Session`, `Workspace`, `Tab`) can be extracted into opt-in `pub(crate) trait` extensions (see [lifecycle-and-behavior.md](./lifecycle-and-behavior.md)) so callers only bring them into scope where needed.

### 2. Uniform Modal Overlay Hook (Optional Polish)
- Give interactive overlays (`Switcher`, `RenamingTab`, and split/drag modes) a unified session-level dispatch helper:
  - `handle_key(&mut self, bytes: &[u8]) -> OverlayResult`
  - `handle_mouse(&mut self, evt: &MouseEvent) -> bool`
  - `chrome_overlay(&self) -> Option<ChromeOverlay<'_>>` / `render(&mut self, compositor: &mut Compositor, theme: &Theme)`
- Keeps `mux/input.rs` and `mux/render.rs` short and makes Plan 05 feature gating (`choose-tree`, `copy-mode`) trivial.

---

## Verification Checklist
- `src/vte/mod.rs` drops from ~1700 lines to ~300–400 lines of high-level `Grid` + `Perform` routing.
- Full `vte::tests` and `session_tests` suites pass with zero parser regressions (`cargo test` + VT benchmarks).
