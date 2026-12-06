# 65. Feature Ownership Contract — Parse, Typestate, and the End of Scattered Latches

> Motivation chain: stray "2" tab-bar artifact (hard to locate: three owners) →
> "every lifecycle should be like Sixel" → "what file handles each feature?
> everything seems scattered" → industry terms: **Parse Don't Validate**,
> **Typestate**, **Orthogonal/Faceted Design**.

## 1. The diagnosis: mechanism organization vs. feature organization

`src/` is organized by mechanism — `parser/`, `vte/`, `compositor/`, `simd/`,
`sink/`. That is correct for hot-path machinery (SIMD diffing, cell storage,
frame output all want to live next to the data layouts they exploit). But a
*feature* (sixel, attention, copy mode…) cuts across mechanisms, so without a
second rule, each feature gets shredded into 3–6 files and invisible field
clusters inside `session.rs` (5,286 lines at the start of this wave).

Evidence before this doc: graphics was stateless fire-and-forget
(`session.rs` ApcForward pump, no model); attention's behavior lived in four
Session-private functions + a 120-line egress block inside `render_frame`,
while its latches sat in `HostBridge`; copy mode's keymap (~180 lines) and
choose-tree's (~50) lived in the stdin dispatch chain of `main.rs`; the tab
bar's three redraw latches (`tab_bar_dirty`, `tab_bar_had_overlay`,
`prev_attention`) lived in `Session` while the bar itself lived in `tabbar.rs`.
By contrast `vte/sixel.rs` proved the target shape exists: one state machine,
named transitions, latch-not-queue, over-count bias.

## 2. Terminology positioning

- **Parse, Don't Validate** — adopted at every protocol boundary: `KvHeader::parse`
  (APC: header-only scan at ingest → typed `id/z/cols/rows` downstream; the
  render pass never re-inspects bytes); `expand_key_seq` (keybinds.toml token →
  wire bytes at build time; the trie holds only validated sequences);
  `CopyInput`/`TreeInput` (classify-then-act: `main.rs` matches on outcomes,
  never re-parses raw chunks).
- **Typestate** — adopted in its *data* form, not its generic form: `GraphicsState`
  slot lifecycle (empty → live → evicted), `SixelState` (Disarmed → Armed →
  latched-clear), `KeyEngine` (state = trie node index — "waiting for chord"
  is literally a position, impossible to represent illegally). The earlier
  proposal to add an `InputOwner` enum as a global input-mode typestate was
  **rejected** after trial: it modeled the pipeline, not the features, and
  duplicated modal knowledge (tree/rename/copy each already own their capture
  sites). Rejected here so it is not reintroduced.
- **Orthogonal / faceted decomposition** — this contract *is* it: the facet is
  the feature, not the layer. Composition happens at the five fixed hook
  points below, which is what keeps facets from knowing about each other.

Non-goals (deliberate, same reasoning as docs/35): no `trait Feature`
registry, no dyn dispatch in input or render paths, no runtime-erased state
lists. Features are compile-time known; the "framework" is a convention plus
one manifest file.

## 3. The contract

**Rule 1 — one owner file per feature, named after it.** The file holds the
feature's state type(s), transitions, and policy. Cross-module `impl`s are
allowed when the state must hang off an existing aggregate (`Pane::route_copy_input`
lives in `copy_mode.rs`).

**Rule 2 — the five verbs.** Every lifecycle implements the `SixelState`
shape as applicable: `note_*` (arm/update; **latch, never queue**; O(1)),
`take_*` (edge-triggered consume), mirror-diff (session field = "what the
host was last told"; emit only on change), disarm/reset (screen clear, RIS,
scroll), and **zero idle cost** (one bool/Option check when the feature is
unused: `graphics_is_empty()`, `is_idle()`).

**Rule 3 — effects are decided by data, applied by the caller.** `route_copy_input`
returns `CopyInput`, `handle_input` returns `TreeInput`, `KvHeader` is a
parsed struct. Owners never touch `Session`, the frame buffer beyond their
sink argument, or global state. This is simultaneously the borrow-checker
discipline (snapshot values, drop borrows, then mutate) and the
parse-don't-validate discipline.

**Rule 4 — five hook points, each a one-to-three-line call site:**
① VTE dispatch (`vte/host.rs`, `vte/dcs_apc.rs` — `note_*`),
② `HostEvent` variants (presentation pump, `session.rs`),
③ render pass (`session.rs` blit/force/drain sections),
④ input dispatch (`main.rs` outcome matches; keymaps live in owners),
⑤ IPC (`dispatch_control_command`).
A feature answering to "grep its name gives one file + these lines" is compliant.

**Rule 5 — over-count bias.** Anything ambiguous resolves toward redundant
(re-)emission, never toward silence (docs/63's rule, generalized: graphics
delete-all on ambiguous `a=d`, prompt guards swallow control bytes, dead-end
chords replay app-owned prefixes).

**Rule 6 — inside a feature: State / Layout / View, with Layout as shared
algebra implemented as methods on the unit types.** A feature file decomposes
into three kinds of code, and the middle one is *not per-feature*:

- **State** — protocol-derived facts + latches; transitions only via
  `note_*`/`take_*` (Rule 2). Owns no geometry.
- **Layout** — pure cell-space algebra composed from `geom.rs` vocabulary:
  `CellSize` (`max`/`padded`/`fit_within`), `Rect::centered_in`,
  `Rect::inset_all`, `RowFlow` (`total`/`centered_start`/`place -> ColSpan`),
  `PxExtent` + `CellPx::cover_rect` (the one px->cells crossing), `ColSpan`.
  They are `impl` methods on the types — dot-discoverable, `const`,
  allocation-free — so "how do I center a popup" has exactly one answer in
  the repo, and any feature composes the same math instead of re-deriving
  `(outer - inner) / 2` folklore.
- **View** — paints cells/bytes from state + layout.

Case study (why this rule exists): `ChooseTreeEntry::display_len()` hardcoded
`10 // " ● active"` / `11 // " ⚑ stashed"` — width *re-derived* from memory of
what `draw_entry_row` writes, already off by one phantom cell per badge, and
silently wrong the moment the badge text changed. Fixed by making the content
format one type: `EntryLine` + `PREFIX_*/SEP/BADGE_*` constants, which LAYOUT
`measure()`s and VIEW writes — layout now measures exactly what view paints,
enforced by `display_len_measures_the_painted_line_exactly`. The tab bar's
center/advance/overflow loop became `RowFlow` consumers with byte-identical
output (its hit-test assertions passed untouched) — which is the reuse test:
a shared algebra is proven by two features composing it, not by declaring it.

Non-goal restated: no `trait Layout`, no scene graph, no retained layout
nodes. The algebra is functions and `impl` methods on Copy types; the "model"
is the type discipline, not runtime machinery.

## 4. Manifest (post-wave-2)

| feature | owner | state | hooks used | host-visible mirror |
|---|---|---|---|---|
| keybindings | `keybindings.rs` | `KeyEngine` trie | ④ | — |
| sixel | `vte/sixel.rs` | `SixelState` | ①③ | `compositor.sixel_active` |
| graphics (kitty) | `vte/graphics.rs` | `GraphicsState` ledger | ①②③ | overlay force-pass |
| pointer shape | `vte/host.rs` + Session mirror | pane `Option<Box<str>>` | ①②③ | `host_pointer` |
| progress 9;4 | same | pane `Option<(u8,u8)>` | ③ | `host_osc9` |
| attention | `attention.rs` | (latches in `HostBridge`) | ①②③⑤ | badge diffs in `TabBar` |
| copy mode | `copy_mode.rs` | `CopyModeState` + `Pane::route_copy_input` | ③④ | tab-bar search overlay |
| choose-tree | `choose_tree.rs` | `ChooseTreeState::handle_input` | ③④⑤ | — |
| tab bar | `tabbar.rs` | `dirty/had_overlay/prev_attention` (in-struct) | ③ | — |
| stash / zoom / splits | `session.rs` (tree mechanics) | BSP arena | ③⑤ | — |
| tree lifecycle | `tree_event.rs` (vocabulary) + owners | `TreeEvent` | ①③ | compositor invalidation |
| paste framing | `paste.rs` | `PasteFramer` | ④ | — |
| IPC parser | `ipc.rs` | `ControlCommand` / `ControlParseError` | ⑤ | — |

## 5. Waves landed (commits)

1. `perf(render)` — mirror diffs + alloc-free SGR-58/OSC-9 (contract applied to
   pointer/progress before the contract was written; the two `*_mirror_*`
   tests are its edge-triggered pin).
2. `feat(graphics)` — new citizen written contract-first; the explicit-delete
   no-latch decision (host already erases) found by its own test.
3. `refactor(choose-tree)` → `refactor(attention)` → `refactor(copy-mode)` →
   `refactor(tabbar)` — pattern application; `main.rs` 944 → 784 lines, `session.rs` 5,286 → 5183,
   `session.rs` −3 fields, 164 tests green throughout, behavior diffs only
   at documented bug fixes.
4. `refactor(paste)` — `PasteFramer` owns bracketed framing (linear stream
   bytes + `(start,end)` span metadata, no nested staging). `TreeEvent`
   dispatch — detach/resize/focus are one exhaustive contract; detach and
   resize latch host-pixel invalidation through the existing sixel/graphics
   clear latches before state is dropped. IPC parse-once — `ipc.rs` owns
   `ControlCommand::parse`; `dispatch_control_command` matches typed fields and
   never re-tokenizes (arity/alias errors become `ControlParseError` before any
   state is touched). 182 tests.

## 6. Follow-ups (known, listed so they stay visible)

- Host-side erase semantics for kitty-protocol images vary by terminal
  (cell-attached vs composited); the ledger is correct for cell-attached
  hosts and harmless elsewhere (docs/64 host matrix governs).

## 7. Verification

182/182 suite; per-wave test additions: `attention_seq` sanitization,
`route_copy_input` faithfulness pins (query-set-on-no-match, invalid-UTF8
fall-through, control-byte swallow), tab-bar latch economics, graphics ledger
lifecycle + eviction + APC dispatch wiring, keybinding trie + config layering.
`main.rs`/`session.rs` contain zero feature-local keymaps; `grep -rn "b'q' | 0x1b" src/main.rs` → empty.
