# Plan 01: Attention Owner & UI Boundary Decoupling

## Problem Today

1. **State leaked onto `Session`**: `Session.prev_active_key: Option<(usize, u32)>` exists solely for attention drain edge detection (`bell while watched` vs `bell arrived before focus arrived`).
2. **Split egress path**:
   - `FrameEvents::flush` (`src/mux/render.rs`) formats active-pane `HostEvent::Notification` inline via `attention::attention_label` + `attention::attention_seq`.
   - `Workspace::drain_attention` forwards to `attention::drain` (`src/mux/attention.rs`), which handles active-pane `BEL` plus hidden and stashed `HostEvent::Notification`s.
3. **Duplicated pane-name lookup**:
   - `attention_label` (`tab N · <title|proc>`), stashed pane formatting in `attention::drain` (`stashed #id · <title|proc>`), `open_switcher` (`src/mux/input.rs`), `cmd_list_tree`, and `cmd_list_stashed` (`src/mux/ipc.rs`) each independently resolve pane title vs process name with inconsistent fallbacks (`"pane"`, `"shell"`, `"task"`).
4. **UI-layer leakage**: `src/ui/tabbar.rs` imports `crate::mux::osc_7501::Attention` and stores `prev_attention: Vec<Option<Attention>>`, even though it only displays `Option<char>`.

---

## Proposed Design

### 1. Make `Attention` a Stateful Owner (`src/mux/attention.rs`)
- Move `prev_active_key: Option<(usize, u32)>` out of `Session` into `pub struct Attention` (held as a private/mux-internal field on `Session` initialized via `Attention::new()`, not public raw-field construction).
- Rename helpers inside `mux::attention` without repeating the module prefix (`label`, `seq`, `tab_badges`, `flush`) and consolidate **all** attention egress into one method:
  ```rust
  impl Attention {
      pub fn flush(
          &mut self,
          workspace: &mut Workspace,
          active_notifications: impl Iterator<Item = (String, String)>, // or drain active pane too
          fb: &mut FrameBuffer,
      );
  }
  ```
- Remove `Workspace::drain_attention` pass-through in `src/mux/workspace.rs`.
- `FrameEvents::flush` in `src/mux/render.rs` stops calling `attention_label` / `attention_seq` directly; it passes active-pane events (or splits non-attention host events like `ApcForward` / `ClipboardWrite` from notifications handled by `session.attention`).

### 2. Canonical Pane Naming Helper (`src/mux/pane.rs`)
- Add a single naming helper on `Pane` (`Pane::label(&self, fallback: &str) -> String` checking host OSC 0/2 title, then process name), and reuse it across `Attention`, `open_switcher`, `cmd_list_tree`, and `cmd_list_stashed`.

### 3. Decouple `TabBar` from `mux::osc_7501::Attention` (`src/ui/tabbar.rs`)
- Replace `TabBar::prev_attention: Vec<Option<Attention>>` with `prev_badges: Vec<Option<char>>`.
- Change `TabBar::note_attention(&mut self, attention: &[Option<Attention>])` to `TabBar::note_badges(&mut self, badges: &[Option<char>])`.
- Remove `use crate::mux::osc_7501::Attention;` from `src/ui/tabbar.rs`.
- `Session::render_tab_bar` maps `attention::tab_attention(...)` -> `Option<char>` badges before calling `self.tab_bar.note_badges(&badges)`.

---

## Verification Checklist
- `ui/` has zero imports from `mux/`.
- `Session` no longer owns `prev_active_key`.
- All existing attention and tab-bar tests pass (`cargo test`), adapting `tabbar::test_attention_latch_and_dirty_economics` to `Option<char>` badges.
