# Smux Architecture & Feature-Composition Plans

This directory outlines concrete exploration tracks for restructuring `smux` features so they are:
1. **Explicit and easy to locate** (clear ownership per subsystem, shallow call chains, no sprawling `impl` monoliths).
2. **Free of duplicate pipelines** (shared command execution, uniform pixel overlay handling, unified config loading).
3. **Toggleable at both compile time and runtime** via single-seam boundaries rather than `#[cfg]` or `if enabled` checks scattered across callers.

---

## Core Design Rules

1. **Derive before storing; own only history**
   - Compute frame-level/query state on demand (`tab_attention`, `Compositor::sync_pixels`) instead of caching stale mirrors.
   - Keep persistent history/latches (`prev_active_key`, `prev_attention`, `dirty`, `DamageTracker`) **inside the feature owner struct**, not on `Session`.
   - Use short-lived borrowed contexts (`struct Ctx<'a>` like `FrameExtras<'a>`, `DcsApcHandler<'a>`, `RenderTx<'a, S>`) to group multi-argument passes and enable Rust split-borrows cleanly.
2. **Keep layers cleanly separated**
   - **Parser / VTE**: decodes bytes into neutral grid/host state and events.
   - **Mux / Policy**: applies workspace lifecycle, attention rules, routing, and commands.
   - **UI (`compositor`, `tabbar`, `switcher`)**: receives primitive render inputs (`Rect`, cells, `Option<char>` badges, strings) — never imports mux protocol internals like `mux::osc_7501::Attention`.
3. **Single-seam feature gating**
   - Compile-time gating (`#[cfg(feature = "...")]` `mod imp;` vs `mod noop;`) lives **inside the owner module**, exposing an identical API (and zero-sized `noop` types when off).
   - Runtime gating lives as a typed policy injected from central config into the owner struct.
4. **Concise namespacing & encapsulation**
   - See [naming-and-namespacing.md](./naming-and-namespacing.md): let modules and structs carry domain context (`attention::label`, `sixel.arm`, `pane.label`), and keep struct fields private by default (construct via `new`/`from_*`, read via accessors).
5. **Lifecycle-grouped behavior (thin callers)**
   - See [lifecycle-and-behavior.md](./lifecycle-and-behavior.md): split `impl` blocks by lifecycle role (or implement small shared lifecycle traits for multi-type phases) so callers invoke one contract instead of computing flags and wiring steps manually.

---

## Plan Tracks (Recommended Branch Order)

| Order | Plan | Focus | Risk / Scope |
|---|---|---|---|
| 1 | [01-attention-and-ui-decoupling.md](./01-attention-and-ui-decoupling.md) | Own `Attention`, unify egress, decouple `TabBar`, extract `Pane::display_name` | Small, clean win |
| 2 | [02-pixel-overlay-unification.md](./02-pixel-overlay-unification.md) | Unify Sixel + Kitty handling in `PixelOverlay`, `HostBridge`, and `compose_pane` | Small |
| 3 | [03-command-and-ipc-unification.md](./03-command-and-ipc-unification.md) | Deduplicate `spawn_split` and unify `input::Action` / `ipc::ControlCommand` dispatch | Medium |
| 4 | [04-unified-config-and-runtime-toggles.md](./04-unified-config-and-runtime-toggles.md) | Central `src/config.rs` (`serde` + `toml`), retire custom KV parsers, add `[features]` policies | Medium |
| 5 | [05-compile-time-cargo-features.md](./05-compile-time-cargo-features.md) | `Cargo.toml` feature flags (`pixels`, `attention`, `ipc`, `copy-mode`, `choose-tree`, `mouse`) via `imp`/`noop` seams | Medium (compile-matrix) |
| 6 | [06-vte-and-overlay-decomposition.md](./06-vte-and-overlay-decomposition.md) | Split `vte/mod.rs` by protocol family (`csi`, `osc`) & normalize modal overlay hooks | Large refactor |

Each plan is designed to be explored independently on its own branch (e.g. `explore/01-attention-boundary`) and verified with `cargo test` and `cargo clippy --all-targets`.
