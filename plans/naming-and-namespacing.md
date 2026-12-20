# Naming & Namespacing Guidelines

When the module path, parent struct, or parameter type already supplies the domain context, **do not repeat it as a prefix or suffix on functions, methods, structs, or variants**.

---

## Core Rules

1. **Let the module or receiver namespace for you**
   - Inside `mux::attention` or on an `Attention` struct:
     - Prefer `attention::label(...)`, `attention::seq(...)`, `attention.flush(...)`
     - Avoid `attention::attention_label(...)`, `attention::attention_seq(...)`, `attention.drain_attention(...)`
   - Inside `vte::sixel` (`SixelState`) or `vte::graphics` (`GraphicsState`):
     - Prefer `sixel.arm(...)`, `sixel.clear()`, `sixel.overlay()`
     - Avoid `sixel.arm_sixel_from_payload(...)`, `sixel.sixel_overlay()`
   - Inside `mux::ipc` (`Ipc` / socket dispatcher):
     - Prefer `list_tabs(&self)`, `split_pane(&mut self, axis)` on the IPC view/handler
     - Avoid repeating `cmd_` everywhere unless distinguishing two namespaces in the same `impl Session` block.

2. **Avoid redundant suffixes when the return type or action is clear**
   - Prefer `Compositor::live_pixels(&self)` / `has_live_pixels(&self)` over `Compositor::get_live_pixel_rects_list(&self)`.
   - Prefer `Pane::label(&self)` or `Pane::name(&self)` over `Pane::pane_display_name_string(&self)`.
   - Prefer `TabBar::note_badges(&mut self, badges: &[Option<char>])` over `TabBar::note_tab_attention_badge_list(...)`.
   - Use short, consistent verbs:
     - `parse` / `from_*` — Fallible parsing / conversion
     - `new` — Constructor
     - `take_*` — Consume/drain owned latch or buffer (`take_events`, `take_bell_latch`, `take_pixel_overlay`)
     - `note_*` — Record an observation / state transition (`note_span_write`, `note_badges`)
     - `sync_*` — Reconcile declared state against previous state (`sync_pixels`, `sync_mirrors`)
     - `clear` / `disarm` — Drop transient state without draining output
     - `flush` / `drain` — Emit or empty accumulated buffers/events

3. **Distinguish only when two things share one scope**
   - On `HostBridge` (`vte/host.rs`), two graphics engines live side-by-side (`sixel` and `graphics`), so keeping `sixel_overlay` / `arm_sixel` / `arm_graphics` on `HostBridge` avoids ambiguity, while keeping methods *inside* `SixelState` and `GraphicsState` concise (`arm`, `clear`, `overlay`).
   - Once unified behind a single boundary (`clear_pixels`, `disarm_pixels`, `take_pixel_overlay`), drop protocol-specific words (`sixel`) from shared compositor/session methods (`invalidate_pixels`, `sync_pixels`).

4. **Name intermediate pipeline structs compactly**
   - Single-pass context/handoff types should reflect *when* or *what* they represent without filler words like `Manager`, `Helper`, `HandlerImpl`, `ContextData`:
     - Good: `FrameExtras`, `FrameEvents`, `PixelOverlay`, `BarPass`, `Csi<'a>`, `Osc<'a>`, `Attention`.
     - Avoid: `AttentionFeatureManager`, `PixelOverlayDataHelper`, `TabBarRenderPassContext`.

5. **Keep struct fields private by default (do not expose fields just for construction)**
   - External callers should construct structs via `new(...)` / `from_*` / `Default` (or receive them from an owner method) and read values via focused accessors (`layer.rects()`, `cfg.theme()`), rather than building `Foo { field: ... }` directly across module boundaries.
   - Making fields `pub` locks callers to internal layout, bypasses invariants, and turns future additions (caches, feature flags, latches) into breaking changes across every struct literal.
   - Exception: small, inert geometry/data records whose fields *are* the API (`Rect`, `Pos`, `GridSize`) — keep stateful owners (`Session`, `Attention`, `HostBridge`, `TabBar`, `Compositor`) and multi-field configs (`Config`) encapsulated with private fields.
