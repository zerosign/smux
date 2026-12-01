# 60. VS16 Emoji Promotion & Wide-Pair Invariant — Implementation Plan

> Companion to [59_emoji_presentation_vs16_and_nerd_font_width_alignment.md](59_emoji_presentation_vs16_and_nerd_font_width_alignment.md).
> Doc 59 diagnosed the problem; this plan is the contract-aware execution breakdown. Where doc 59 and this plan disagree (emoji-range tables, PUA handling), this plan supersedes — see §2.

---

## 1. High-Level Framing

### 1.1 Which boundary is violated

`smux` is a **width-model mirror**: the pane grid column a cell occupies must equal the number of columns the host terminal (`foot`) advances when the renderer emits that cell. The entire output pipeline (`PhysicalCursor` absolute CUP, `JUMP_COST_THRESHOLD` bridging, `ECH` blank runs, damage rows) is only correct while this holds:

> **Wide-Pair Invariant (WPI)** — *Every cell with `width == 2` owns exactly one continuation cell at `col + 1` with `width == 0, flags = FLAG_WIDE_SPACER`, unless it is clipped at the row's right edge (then the primary must be blanked). The grid never contains a "half" pair.*

Today WPI is established in exactly one place (`print_char`'s `char_w == 2` branch) and assumed in several others (`simd.rs` spacer skip/bridge guard, `print_ascii_run` fallback, `resize_matrix` edge clip). The violation for opencode-style content is:

1. `U+26A0 ⚠` prints as width 1 (`unicode-width` agrees: text-presentation default).
2. `U+FE0F` arrives → `is_extender` → **dropped** (`vte/mod.rs:623–648`) when Mode 2027 is off.
3. `foot` renders `⚠️` in the emoji font, advancing **2** columns.
4. The renderer emits the rest of the run with relative advances after one absolute CUP; every following glyph lands 1 column right of its grid home. `back` records grid state, not host state → **never self-heals**. Orphaned `)`, `)")`, failed `EL` clears = downstream symptoms.

Verified empirically with the exact `unicode-width 0.2` tables in use:

| Char | `fast_char_width` | Host advance (foot) | Desync? |
|---|---|---|---|
| `⚠` U+26A0 | 1 | 1 (text default) | no |
| `⚠️` U+26A0 U+FE0F | 1 (VS16 dropped) | 2 | **yes** |
| `✨` U+2728 | 2 (unicode-width fallback) | 2 | no |
| `‼` U+203C | 1 | 2 | **yes** |
| `✖` U+2716 | 1 | 1 (no VS16) | no |
| `✖️` U+2716 U+FE0F | 1 | 2 | **yes** |
| `U+F03EB` (Nerd) | 1 | 1 (single-width glyph in NF fonts) | no |
| `#️⃣` keycap | 1 | 2 | **yes** |

Corrections to doc 59 based on this evidence:
- **§2.2 is wrong**: `✨` already gets width 2 via the `unicode_width` fallback; no dingbat table needed. The only offenders are **VS16-promoted** sequences.
- **§2.3 needs no action**: Nerd Font PUA icons are single-width advances in the fonts `foot` loads; width 1 already matches the host. Promoting them would *create* desync. Decision: PUA stays width 1.

### 1.2 The rule to implement (and the precedent)

`tmux` master solved exactly this with `variation-selector-always-wide` (**default `on`**, `options-table.c:834`): when `U+FE0F` is combined onto a preceding width-1 cell, force the combined cell to width 2. `opencode`'s own layout engine (`packages/tui/src/util/string-width.node.ts`) likewise bills any cluster containing `U+FE0F` as 2 columns, confirming that both modern hosts **and** modern clients assume VS16 = 2 cells.

> **Adopted rule: unconditional promotion.** `U+FE0F` arriving at a position immediately right of a promotable width-1 graphic cell promotes it to a wide pair. No emoji property table.

Rejected alternatives (trade-offs):
- **Exact `Emoji=Yes ∧ ¬Emoji_Presentation` table** (hand-rolled, or `unicode-properties` crate): more "correct" per UTS#51 in theory, but diverges from what `foot`/`tmux`/clients actually do with VS16, costs either ~200 lines of frozen data or a new dependency + init-time table lookups. The mispredict class (non-emoji base + VS16) is vanishingly rare in practice and already mismatches on `tmux` too.
- **Per-host width policy negotiation** (probe `XTVERSION`/capabilities): async state machinery against the project's single-pass ingestion design; overkill while `foot` is the designated host (§README). If ever needed, the seam already exists: rule lives in one function (§3.1 `vs16_promotes`), so a policy is a parameter later, not a refactor.

---

## 2. Contract Changes (explicit)

### C1 — `vte::screen` gains the WPI as a first-class API (new)
WPI enforcement is currently open-coded at five sites (see C2 list). Centralize it on `ScreenBuffer`:

```rust
impl ScreenBuffer {
    /// Writes `primary` at `idx` as the left half of a 2-column pair and a
    /// `FLAG_WIDE_SPACER` continuation at `idx + 1`. Blanks the pair instead
    /// (returns false) when the primary would be clipped at the row edge.
    pub fn place_wide_pair(&mut self, idx: usize, primary: TerminalCell, spacer: TerminalCell) -> bool;

    /// If the cell at `idx` is a wide primary or spacer, clear the whole pair.
    /// Returns true when a cell outside `idx` was also cleared (caller extends damage).
    pub fn break_pair_at(&mut self, idx: usize) -> bool;

    /// Expands `cols` to fully cover wide pairs intersecting the range
    /// (leading spacer pulls `start` left by 1; trailing primary pushes `end` right by 1).
    pub fn pair_closed_range(&self, row: usize, cols: Range<usize>) -> Range<usize>;
}
```
- **Reuse, not new machinery**: these wrap the pair writes that already exist inline in `print_char` (`vte/mod.rs:705–719`) and the overwrite guards (`vte/mod.rs:682–687`, `vte/mod.rs:543–553`). `TerminalCell` layout is **unchanged** (still 16 B / 4-per-line); promoted pairs are bit-identical in shape to CJK pairs, so **every downstream consumer of WPI is unchanged by construction**: `simd.rs` spacer skip (`simd.rs:189`), bridge guard (`simd.rs:106`), ECH-run guard (`simd.rs:251–258`), grapheme emit (`simd.rs:276–283`), `resize_matrix` edge clip (`screen.rs:222–225`), scrollback rows (`ring.rs`), damage.

### C2 — Width decision function stays pure; promotion is a *sequence*, not a *character property*
`fast_char_width` (`screen.rs:8`) keeps its contract `char → advance-if-standalone`. VS16 promotion is contextual (depends on the neighbor cell) and therefore lives in the dispatcher next to the existing extender classification (`vte/mod.rs:623`), not in `fast_char_width`. One tiny new helper:

```rust
// vte/screen.rs — single seam for the adopted rule (future host-policy hook)
#[inline(always)]
pub fn vs16_promotes(prev: &TerminalCell) -> bool {
    prev.width == 1 && prev.flags == 0 && prev.codepoint > 32
}
```

### C3 — Primitives used (no new `*_x/*_y` parameters anywhere)
- Pair coordinates flow as `GridPos` (`bsp.rs:89`), ranges as `Range<usize>` bounded by `GridSize`.
- `CellExtras.graphemes.last_cell_pos` changes from `(usize, usize)` tuple to `GridPos`, exposed via `anchor_pos() -> Option<GridPos>` for the Mode-2027 path (C4). Tuples `(usize, usize)` in `RenderExtras` HashMap keys are **left alone** (hash-key churn for zero benefit; separate follow-up if ever).
- Damage stays row-granular: `viewport.damage.mark_row(row)` — no `DamageTracker` API change.
- Cursor/viewport sync reuses `sync_cursor()` (`vte/mod.rs:420`) and `mark_row_wide`.

### C4 — Mode 2027 grapheme path gets the same promotion contract
`try_append_grapheme` (`extras.rs:90`) appends VS16 to the pool string **without** changing cell width → the renderer emits the cluster, host advances 2, grid says 1: the same bug through the other door. Contract update: after a successful append of `U+FE0F`, if the anchor cell is promotable (C2), promote the anchor to a wide pair and advance the cursor. Also guard staleness: append only when `anchor_pos` is the cell immediately left of the cursor (tmux requires the same; today a CUP between base and VS16 mis-writes to an off-cursor cell — latent bug fixed here).

---

## 3. Change Breakdown & Impact Analysis

### Phase A — Invariant ownership (`vte/screen.rs`, `vte/mod.rs`)
| Change | Impact |
|---|---|
| Add `place_wide_pair` / `break_pair_at` / `pair_closed_range` | New API on `ScreenBuffer`; fields already `pub(super)`-adjacent within `vte` module — no visibility leak beyond `PaneGrid` |
| Rewrite `print_char` wide branch (705–719) and overwrite guards (682–687) to call helpers | Identical behavior for existing CJK path; pure refactor; covered by existing tests (`test_vte_wide_char_overwrite`) |
| Rewrite `print_ascii_run` wide-fallback loop (541–555) via `break_pair_at` | Same |
| **Do not touch**: ASCII SIMD fast path (596–607 run version) | Hot path byte-for-byte unchanged; VS16 is never ASCII, so it cannot enter the fast path |

### Phase B — VS16 promotion, clustering OFF (`vte/mod.rs::print_char`)
Replace the `else if char_w == 0 { return; }` dead-end for `c == '\u{FE0F}'`:
```
if c == '\u{FE0F}' and grid/cursor guard ok:
    prev_idx = row_start(row) + (cursor.col - 1)   // requires cursor.col >= 1, cursor adjacent (col > 0), same row
    if vs16_promotes(cells[prev_idx]) and prev_idx is not the row's last column:
        promote via place_wide_pair (inherit pen colors/attr of the primary cell for the spacer)
        cursor.col += 1; mark_row_wide(row); damage.mark_row(row); sync_cursor()
    else: ignore (today's behavior)
```
| Impact surface | Assessment |
|---|---|
| Row edge / wrap | Promotion is skipped when the primary sits at the last column — matches host, which already committed the base glyph there (doc 59 `test_vte_vs16_line_end_wrap`). tmux's `cx == sx` special case is unnecessary: smux wraps *before* printing, never holds a deferred-wrap state |
| Cursor lands on spacer (`col` on a `FLAG_WIDE_SPACER` cell) | `vs16_promotes` fails (width==0) → VS16 ignored. Host: spacer is already 2-col total. Consistent |
| Keycaps `#`/`0–9` + `U+FE0F` + `U+20E3` | Promotion happens at `U+FE0F` → width 2; `U+20E3` (width 0) then ignored → matches host (keycap = 2 cols). Falls out for free; test it |
| `REP` after VS16 (`last_graphic_char == Some('\u{FE0F}')`) | Repeated VS16 hits the guard (prev already width 2) → no-op, no double promotion |
| DSR-6/CPR report | Reports grid cursor col = host col once WPI holds → self-consistent |
| Scrollback / reflow / resize | Promoted pairs are normal pairs; `resize_matrix` edge-clip already blanks sliced primaries |
| Sixel / Kitty | Untouched (pixel positioning via `CellPx`, not cell widths) |
| Copy-mode & mouse | **Known pre-existing gap** (also affects CJK today): hit-testing/selection do not map a spacer cell to its primary (`copy_mode.rs` has no spacer logic). Promoted emoji widens exposure but introduces nothing new — sequenced as Phase E, not patched inline |

### Phase C — Promotion inside the Mode-2027 branch (`vte/mod.rs`, `vte/extras.rs`)
| Change | Impact |
|---|---|
| `GraphemeState.last_cell_pos: GridPos` + `anchor_pos()` accessor | Internal to `vte`; test accessor already gated `#[cfg(test)]` pattern |
| Adjacency guard before `try_append_grapheme` | Fixes latent stale-anchor write (see C4); changes nothing for well-behaved apps that emit clusters contiguously |
| Promote anchor cell after `FE0F` append success | Anchor cell keeps `FLAG_GRAPHEME` + pool string; `width: 1 → 2` + spacer; renderer emits the whole cluster string (`simd.rs:276–283`) then skips the spacer — host/grid aligned |

### Phase D — Erase/shift family pair repair (doc 59 §3.2 done properly)
| Site | Change | Impact |
|---|---|---|
| `erase_row_cols` (`vte/mod.rs:289`) | Fill `pair_closed_range(row, cols)` instead of `cols`; keep full-row fast path (mask clear + extras clear) | EL/ED/ECH clients (`foot`-driven TUIs use `EL` heavily — opencode included) no longer orphan spacers/primaries. Cost: one pair check per op, O(1) |
| `ED 0/1` (`vte/mod.rs:884, 895`) | **Remove** the partial-row `clear_row_wide(cur_row)` calls | Fixes a real pre-existing flag bug: mask said "no wide chars" while wide pairs survived left of `cur_col`, letting the ASCII bulk-fill bypass its wide scan. Cost: rows that *had* wide chars take the per-range `any(flags/width)` scan (line 505) instead of SIMD fill — negligible, correctness restored |
| `ECH` (`vte/mod.rs:1002`) | Route through `pair_closed_range` + fill | Note: ECH *count* stays in cells (grid units), matching tmux/xterm interpretation |
| `ICH` / `DCH` (`vte/mod.rs:1087, 1066`) | After `copy_within`, call `repair_pairs_in_row(row, range)`: primary without spacer → convert following cell to spacer *or* blank primary at row edge; orphan spacer → blank it | Rare from TUIs (opencode never emits them); O(affected range), no behavior change for pure-ASCII rows (early-out on `!is_row_wide(row)`) |
| `IL`/`DL`/`SU`/`SD`/scroll-up | **None** — whole rows rotate via `row_map`, pairs travel intact | `finish_scroll_damage` already re-marks wide rows conservatively |

### Phase E — Consumer cleanups (same commit series, small)
| Site | Change |
|---|---|
| `simd.rs:106` | `flags == 1` → `flags == FLAG_WIDE_SPACER` (constant hygiene; `f870127` already established named constants) |
| `copy_mode.rs` / `mouse.rs` | Spacer-aware cursor step & selection column mapping (`col+1` spacer → primary `col`). Shared helper `primary_col_of(cells, col)` next to C1 APIs |
| `compositor.rs` | When blitting a pane row into `front`, blank a `width == 2` primary at the pane's last content column (same rule as `resize_matrix`). Pre-existing CJK bleed; promoted emoji makes it more visible in narrow splits, so do it here |

### Phase F — Tests & verification (doc 59 §4, amended)
Unit (`vte/tests.rs`):
1. `test_vs16_promotion_basic` — stream `"⚠️"` → cell0 `width==2`, cell1 spacer, cursor col 2, `is_row_wide(0)`.
2. `test_vs16_text_alignment` — the doc-59 Google-Sheets line; assert post-emoji chars land at expected cols.
3. `test_vs16_line_end_no_promotion` — base at last column → ignored, no desync.
4. `test_v16_on_spacer_and_on_wide_noop` — VS16 after wide/CJK → no-op.
5. `test_keycap_promotion` — `"#️⃣"` → width 2 pair, `U+20E3` ignored.
6. `test_vs16_mode2027_promotes_anchor` — clustering ON: pool keeps cluster, cell promoted + spacer, cursor 2.
7. `test_vs16_stale_anchor_guard` — `CUP` between base and VS16 → no off-cursor write.
8. `test_el_ed_pair_repair` — `EL0`/`EL1`/`ED0` across a pair → no orphan; wide mask stays set on partial erase.
9. `test_ech_ich_dch_pair_repair`.
10. `test_rep_after_vs16_noop`.
11. **Host-symmetry property test**: a small `FakeHost` in tests that consumes the renderer's byte stream with the foot model (VS16/emoji = 2 cols, absolute CUP honored) and asserts its grid equals `compositor.back` after every frame. This turns the invisible invariant into a compile-time-checked regression net — the single most valuable test here.

Regression: `cargo test` (all ~110 pass); `vtebench` suite per doc 44/45; opencode manual pass in `foot` (session view with ✅/⚠️ statuses, markdown headers, keycaps); ASCII typing latency unchanged (hot path untouched by construction).

---

## 4. Lifecycle Walkthrough of the Fix (one promoted emoji end-to-end)

```
PTY bytes  "\u{26A0}\u{26A0}\u{FE0F} done)"
  → parser UTF-8 decode → print_char('⚠') ×2      grid: [⚠ w=1][⚠ w=1][cursor]      host: same (text default)
  → print_char('\u{FE0F}')                        vs16_promotes(prev) ✓
       place_wide_pair                            grid: [⚠ w=1][⚠ w=2][SP][cursor=4]
       cursor+1, mark_row_wide, damage.mark_row   host: emoji font, cursor at 4
  → " done)" ASCII fast path                      cols 4..10 both sides             ✔ no phase drift
render pass (simd.rs):
  diff run → move_to(Pos) absolute CUP → emits "⚠⚠️ done)"
  spacer at col 2 → skipped, counted in advance()  PhysicalCursor col tracks grid col ✔
erase pass:
  CSI K at col 5 → pair_closed_range pulls in col 2..3 pair? No (range starts right of pair) —
  EL from col inside a pair → start pulled left to primary → whole glyph erased           ✔ host: ECH/EL clears ✔
scrollback:
  row flushed whole → spacer travels with primary; copy-mode extraction maps spacer→primary ✔
```

---

## 5. Risks & Explicit Non-Goals

| Item | Decision |
|---|---|
| Hosts without VS16→2 behavior (xterm, exotic builds) | Accepted; same trade `tmux` makes with its default-on option. `vs16_promotes` is the single seam if a `WidthPolicy` ever gates it |
| Regional-indicator flag pairs (each RI width 1, host flag = 2) | **Out of scope** — pre-existing, clustering-mode mitigates; document as known limitation |
| Ambiguous-width (EAW=A) settings on host, wide-PUA custom fonts | Non-goal; smux tracks the `foot` default (`ambiguous=1`). Never guess per-glyph font metrics |
| `RenderExtras` tuple keys → `GridPos` | Deferred cleanup, unrelated to this fix, hash-perf-sensitive |
| Grapheme clusters *without* VS16 whose host advance exceeds base width (e.g. `👨👩` unjoined, skin tones alone) | Skin tones attach via extender/ZWJ paths already; ZWJ sequences without VS16: each emoji wide by default already matches. No change |

---

## 6. Commit Sequencing (bisectable)

1. `refactor(vte): centralize wide-pair invariant on ScreenBuffer` — Phase A, pure refactor, zero behavior change.
2. `fix(vte): keep wide-row mask truthful on partial erases` — Phase D (ED flag bug + erase pair repair), independent, fixes existing CJK artifacts too.
3. `feat(vte): promote preceding cell to wide on VS16 (emoji presentation)` — Phase B + tests 1–5.
4. `fix(vte): VS16 promotion + adjacency guard in Mode-2027 clustering` — Phase C + tests 6–7.
5. `fix(vte,session): ICH/DCH/ECH pair repair + compositor pane-edge clip` — Phase D remainder + Phase E.
6. `test: fake-host width-model symmetry harness` — Phase F.11 + copy-mode/mouse mapping polish.

---

## 7. Implementation Status (branch `fix/vs16-emoji-wide-pair`)

| Commit | Doc-60 Phase | Outcome |
|---|---|---|
| `8a1ecb1` | A — invariant ownership | `ScreenBuffer::{break_pair_at, place_wide_pair, pair_closed_range, is_spacer_at, snap_col_to_pair_start, truncate_row_edge, cell_phys}` + `wide_spacer_for`; `print_char`/`print_ascii_run` overwrites route through them |
| `6d55c5d` | D — erase/shift repair | `erase_row_cols` pair-closes its range; ECH reuses it; ED no longer lies about the wide mask; DCH/ICH pair-atomic |
| `14dbc7c` | B + C — VS16 promotion | `screen.rs` policy seams (`VS16`, `is_grapheme_extender`, `vs16_promotes`); `PaneGrid::{promote_vs16, promote_vs16_at_cursor, combine_grapheme}`; `CellExtras` anchor is `GridPos` + `anchor_pos()`; 13 tests |
| `2de1794` | E — consumer hygiene | `FLAG_WIDE_SPACER` constant in bridge guard; `blit_pane_row` edge-clips clipped primaries |

Tests: 123/123 pass (110 pre-existing + 13 new covering doc-60 §F items 1–7, 8–10 (erase/ECH/ED), 11–13 (DCH/ICH/REP)).

**Design corrections made during implementation (supersede §3 of this plan):**

1. **No repair pass exists.** The originally sketched `repair_pairs_after_shift` (full-row rescan) was rejected: `copy_within` is a uniform translation, so interior pairs *cannot* split; only the two cut ends can. ICH/DCH therefore **snap operation boundaries to pair boundaries** (`snap_col_to_pair_start` for the left cut, spacer absorption for DCH's right cut, `truncate_row_edge` for ICH's edge clip — the rule `resize_matrix` already used). WPI is preserved *by construction*, in O(1).
2. **Ownership placement:** pure width/extender policy = free functions in `screen.rs` (stateless, sibling of `fast_char_width`); cell/mask mutation = `ScreenBuffer`; anchor state = `CellExtras` (physical `GridPos`); cross-structure orchestration (cells + cursor + mask + damage + viewport mirror) = `PaneGrid` methods, matching `erase_row_cols`/`scroll_up_one_line` precedent. `VteDispatcher::print_char` only sequences calls; the ASCII fast paths are untouched by construction (VS16 is never ASCII).
3. `vs16_promotes` allows `FLAG_GRAPHEME` pool cells (their `codepoint` field holds a pool id, not a character), so the 2027 path promotes correctly.

**Deferred (tracked, not silently dropped):**
- Phase E copy-mode/mouse spacer→primary mapping (pre-existing CJK gap; needs its own interaction design pass).
- Phase F.11 fake-host symmetry harness (requires a second width model; the direct WPI-assertion tests currently cover the same contract).
- Doc 61 emoji-rich benchmark fixture guarding promotion throughput (belongs to the regression pipeline work).

## 8. Throughput/Lag Verification (done 2026-12-01)

A/B via `benchmarks/bench_vtebench_ab.py` (new): full vtebench suite driven INSIDE
`smux@f6aba2c` (pre-fix) vs branch build, 3 interleaved rounds, `--max-secs 3`,
~150 integer-ms samples/benchmark/side. Mean-based gate @10%: **12/12 PASS**, max
regression +2.5% (`scrolling_top_small_region`), `dense_cells` −4.7%. The initial
median-gate FAIL on `scrolling_fullscreen` (+14.3%) was a 1-ms bucket-crossing
artifact (means 7.85 vs 7.93 ms, identical p10/p90) and drove the harness fix to
gate on means. Raw samples: `benchmarks/results/vtebench_ab_*.dat`, verdicts in
`vtebench_ab.csv`. Reproduce the base build with
`git worktree add .ab-master f6aba2c && cargo build --release` therein.
ASCII fast paths confirmed untouched by measurement, not just by reasoning.
