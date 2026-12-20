# Plan 05: Compile-Time Cargo Feature Gates (`imp` / `noop` Seams)

## Problem Today

- `Cargo.toml` defines no `[features]` section.
- Every optional capability (Sixel, Kitty graphics, Attention/OSC 7501, IPC socket server, Copy Mode, Choose-Tree, Mouse) is unconditionally compiled and wired directly into `Session`, `HostBridge`, `TabBar`, and `main.rs`.

---

## Proposed Design

Expose granular, composable features in `Cargo.toml` with everything enabled by default so default builds stay unchanged:

```toml
[features]
default = [
    "attention",
    "osc-7501",
    "sixel",
    "kitty-graphics",
    "ipc",
    "copy-mode",
    "choose-tree",
    "mouse",
]
attention = []
osc-7501 = []
sixel = []
kitty-graphics = []
pixels = ["sixel", "kitty-graphics"]
ipc = []
copy-mode = []
choose-tree = []
mouse = []
```

### The Rule: Zero `#[cfg]` Scatter at Call Sites
Each gated feature module contains **one internal swap** (`mod imp;` when enabled, `mod noop;` when disabled) and re-exports the **exact same public type/API**:

1. **`attention` & `osc-7501`** (requires Plan 01 first):
   - When disabled: `Attention` is `struct Attention;` (0 bytes), `flush` consumes/drops notification events or forwards raw BEL cleanly, `tab_badges` returns `&[]`, `ProgramStatus` is zero-sized.
2. **`sixel` & `kitty-graphics`** (requires Plan 02 cleanly):
   - When disabled: `SixelState` / `GraphicsState` / `DcsApcHandler` branches compile to inline no-ops; `PixelOverlay` is empty when both are disabled; `HostEvent::Sixel` / `ApcForward` paths are dead-code eliminated.
3. **`ipc`**:
   - When disabled: `main.rs` doesn't bind the Unix socket or spawn the client mode; `dispatch_command` isn't compiled into the binary.
4. **`copy-mode`, `choose-tree`, `mouse`**:
   - When disabled: their input handlers return `false` (`#[inline(always)]`) and state structs become zero-sized, so `mux/input.rs` and `mux/render.rs` need **no** `#[cfg]` attributes.

---

## Verification Checklist
- CI / local matrix compiles cleanly across:
  - `cargo test` (default all features)
  - `cargo check --no-default-features` (minimal core multiplexer)
  - Single-feature combinations (`--no-default-features --features "sixel,ipc"`, etc.).
