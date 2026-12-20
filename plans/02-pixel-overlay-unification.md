# Plan 02: Uniform Pixel Overlay Composition

## Problem Today

Following the removal of `TreeEvent` and clear latches in favor of `Compositor::sync_pixels`, Sixel and Kitty/iTerm2 graphics still branch separately at two boundaries:

1. **`HostBridge` (`src/vte/host.rs`)**:
   - `PixelOverlay` carries two parallel fields: `sixel: (Option<Rect>, DamageTracker)` and `graphics: (RectList, DamageTracker)`.
   - `HostBridge` forwards `clear_pixels`, `note_span_write`, and `disarm_pixels` manually to both `self.sixel` and `self.graphics`.
2. **`compose_pane` (`src/mux/render.rs`)**:
   - Runs two near-identical blocks:
     - Check `overlay.sixel.0` -> `reemit_strips(...)` -> `to_screen(...)` -> `screen_pixels.push(sr)`.
     - Check `overlay.graphics.0` -> `reemit_strips(...)` -> loop `to_screen(...)` -> `screen_pixels.push(sr)`.

---

## Proposed Design

### 1. Represent Active Pixel Layers Uniformly
Either:
- **Option A (Compact Layer Array in `PixelOverlay`)**:
  Have `PixelOverlay` expose up to two `(RectList, DamageTracker)` layers (or an iterator over active layers) + `unbounded: bool`:
  ```rust
  pub struct OverlayLayer {
      rects: RectList,
      touched: DamageTracker,
  }
  // Construct internally via `OverlayLayer::new(rects, touched)` and expose
  // read-only accessors (`rects(&self)`, `touched(&self)`).
  ```
  - `SixelState` converts its `Option<Rect>` into a 0-or-1 `RectList` via `RectList::push`.
  - `GraphicsState` snapshots its `RectList`.
  - `compose_pane` executes **one** loop over layers (`for layer in overlay.layers()`): call `reemit_strips`, project each rect with `to_screen`, push non-empty rects to `screen_pixels`.
- **Option B (Internal `PixelSink` / helper array inside `HostBridge`)**:
  Keep `SixelState` and `GraphicsState` specialized internally for parsing/eviction, and expose a tiny private `PixelOwner` trait inside `vte` for uniform fan-out (`clear`, `disarm`, `note_span_write`, `take_layer`) so adding a third pixel protocol (e.g. inline images) touches one registration point.

### 2. Handle Scrollback Transition Explicitly
- Double-check what happens if a pane emits pixels, enters scrollback (`is_scrolled_back()`), receives no clear sequence, then exits scrollback: `compose_pane` drops pixel rects from `screen_pixels` while scrolled back (which overwrites host pixels via `force_reemit`), so optionally `Pane::scroll_up` (or `HostBridge::clear_pixels` when scrolled) can also keep `sixel.overlay` / `graphics` consistent so the next frame does not hold phantom overlays.

---

## Verification Checklist
- `compose_pane` has one shared pixel re-emit + screen-projection loop.
- No behavioral change on `sixel` and `apc_graphics` tests (`cargo test`).
