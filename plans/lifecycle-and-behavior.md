# Lifecycle & Behavior Decomposition

Instead of putting dozens of unrelated methods inside one monolithic `impl`—or forcing callers (`Session`, `render.rs`, `input.rs`) to manually calculate intermediate flags and wire multiple steps together—**group behavior around the lifecycle phase it serves**.

---

## 1. Split Large `impl` Blocks by Role or Phase

Keep each `impl` block small and focused on one responsibility:
- **State / queries** (`impl Pane`: geometry, scroll state, naming)
- **Lifecycle phases** (`impl Pane`: `ingest`, `resize`, `clear_damage`, or `impl HostBridge`: protocol arming vs. per-frame overlay drain)
- **Cross-file `impl Session` modules** (`session.rs` tree lifecycle, `render.rs` frame composition, `input.rs` input routing, `ipc.rs` socket commands) when one orchestrator owns several distinct phases.

Even inside a single file, separating `impl Foo` blocks for *construction/core*, *protocol mutations*, and *frame lifecycle* makes what each phase touches immediately legible.

---

## 2. Extract Small Lifecycle Traits When Multiple Types Share a Phase

When 2+ subsystems follow the same caller-side choreography, express that lifecycle as a trait so **the caller executes one uniform contract instead of wiring every concrete type by hand**:

- **Already working in `smux`**:
  - `Widget` (`ui/tabbar.rs`, `ui/switcher.rs`): UI elements expose a uniform draw lifecycle so chrome/overlays don't ask the compositor caller to hand-calculate sub-spans.
  - `RenderBackend` (`ui/compositor.rs`): frames render through one transaction lifecycle (`begin_tx` -> `diff` -> `commit`).
- **Good candidates in the refactor plans**:
  - **Pixel overlays (`vte` -> `render.rs`)**: `SixelState` and `GraphicsState` implement the same pixel lifecycle (`clear`, `disarm`, `note_span_write`, `take_layer`), eliminating duplicate blocks inside `HostBridge` and `compose_pane`.
  - **Modal overlays (`mux/input.rs`, `mux/render.rs`)**: `Switcher`, inline `RenameTab`, and `CopyMode` implement a single interactive lifecycle (`on_key`, `on_mouse`, `chrome_overlay` / `draw`) so input & frame callers don't compute mode guards separately.
  - **Mux features (`Session` hooks)**: optional Session capabilities (`Attention`, telemetry, etc.) implement small hook points (`on_frame`, `on_pane_event`) rather than forcing callers (`close_tab`, `stash_pane`, `render_frame`) to manually invoke every feature's bookkeeping.

---

## 3. Keep Caller-Side Wiring Thin (Compute Inside the Callee)

Whenever a caller starts doing math or multi-step setup before calling a method, pull that calculation *into* the lifecycle method itself:
- **Prefer**: `compositor.sync_pixels(screen_pixels)` (caller only passes current visible rects; `Compositor` diffs against `live_pixels`, calls `force_reemit`, and marks damage rows internally).
- **Avoid**: callers checking latches, iterating damaged rows manually, calling `invalidate_sixel()` in 6 places, and resetting flags by hand.
- **Prefer**: `attention.flush(&mut workspace, ...)` (caller hands over workspace + buffer once; `Attention` tracks focus transitions, formats labels, and decides `BEL` vs `Notification` internally).
- **Avoid**: splitting active notifications in `render.rs`, background notifications in `attention::drain`, and tracking `prev_active_key` in `Session`.

---

## When to Use Inherent `impl` vs. a Trait

| Case | Use | Why |
|---|---|---|
| Single concrete owner (`Session`, `Compositor`, `Attention`) | Split **inherent `impl` blocks** by lifecycle phase | Direct navigation, zero trait boilerplate, static calls |
| Capability exposed only to opt-in consumers (`PaneVisit` on `Workspace`, `TabPanes` on `Tab`) | **Extension/capability trait** (`pub(crate) trait`) | Keeps inherent API clean; methods only exist in scope where the trait is imported |
| 2+ types plugged into the same caller loop (`SixelState` + `GraphicsState`, modal overlays, `RenderBackend`) | **Shared lifecycle trait** | Caller stays generic/uniform (`for src in ...`), adding a new variant requires zero caller re-wiring |
| Compile-time disable (`#[cfg(feature = "...")]`) | **`imp` / `noop` module swap** exposing the same concrete `impl` / trait impl | Callers compile cleanly whether enabled or disabled |
