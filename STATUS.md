# STATUS

Operational state + handoff TODO. Design rules live in
`docs/65_feature_ownership_contract.md`; this file is only "where the work
stands right now". Newest first.

## 2026-12-06 — state

HEAD `2d1c84a refactor(clippy): fix pedantic findings in the design, not the lint list`

Verified at HEAD: `cargo test` 189 passed / 0 failed / zero warnings,
`cargo build --release` OK. **Bench A/B vs `fa23760` has NOT been run** —
`inline(always)` → `inline` is a global change and the layout/algebra edits
touch per-frame paths, so this must be confirmed before more perf-sensitive
work (see TODO 1).

Recent commits:

| commit | what |
|---|---|
| `2d1c84a` | clippy-pedantic pass, fixed not suppressed (SplitRatio, unit seam, CsiParams.prefix, push_decimal, PasteFlush, ChromeOverlay) |
| `fa23760` | one screen split (`ScreenLayout`) + one width oracle (`char_cells`/`text_cells`), wide-aware row writer, monotonic tab ids |
| `c952ead` | TreeEvent lifecycle + IPC `ControlCommand` parse-once |
| `6da4e57` | `PasteFramer` extraction |

### Stray glyph in the tab bar ("stray 2" after closing tabs / resize)

Structurally addressed, **not yet confirmed by a manual repro**. Causes found
and fixed:

1. `RowCursor::write_str` wrote one cell per `char` and `layout_tabs` measured
   labels with `str::len()` (bytes) + hardcoded `ACTIVE_PREFIX_COLS`/
   `BADGE_COLS`. Wide/ambiguous glyphs (`⏳`, `●`, CJK/emoji titles) desynced
   the compositor's column model from the host terminal's, so the diff thought
   a stale cell was already correct and never re-emitted it. Now: display-cell
   measurement + `FLAG_WIDE_SPACER` emission, sharing `cell::spacer_for` with
   the VTE.
2. Pane blit clipped to the FULL screen, so a stale/oversized pane rect could
   paint the chrome row. Now clipped to `ScreenLayout::content`.
3. `rows - 1` / `base_y` was re-derived at six call sites (one hardcoded
   `base_y = 1`, wrong for a bottom bar). Now only `Session::layout()`.
4. Tab ids came from `tabs.len() + 1`, so closing a tab recycled an id that
   another tab still answered to. Now `next_tab_id`.

Regression tests at HEAD: oversized pane cannot paint the bar row; closing 3
of 5 tabs leaves no stale labels and keeps `front == back`; tab ids stay
unique after close+create.

Manual check still owed (fast, in a real terminal): open 5 tabs, rename a few
with CJK/emoji titles, close 3, resize the window narrow→wide, and confirm no
residue on the bar row.

## TODO

### 1. Bench A/B (do first — gates everything else)

```sh
cargo build --release --target-dir /tmp/ab-head
git worktree add /tmp/ab-base fa23760 && (cd /tmp/ab-base && cargo build --release)
python3 benchmarks/bench_vtebench_ab.py \
  --base /tmp/ab-base/target/release/smux \
  --opt  /tmp/ab-head/target/release/smux --runs 3
```

12 benchmarks, FAIL threshold = >10% median regression. Last known baseline
(`6da4e57` vs `c952ead`): all 12 PASS, noise floor ≈ ±1%. If a case regresses,
suspect the `inline(always)` → `inline` sweep on `simd.rs`/`sink.rs`/
`cell.rs` hot helpers before blaming the layout work — selectively restore
`#[inline(always)]` there (that is a measured decision, not a lint fix).

### 2. Remaining `clippy --all-targets -- -W clippy::pedantic` findings

Inventory at HEAD: **39** in the bin target, **202** with `--all-targets`
(the delta is test code). Reproduce the list with:

```sh
cargo clippy --all-targets --message-format=json -- -W clippy::pedantic \
  | python3 -c 'import sys,json,collections; c=collections.Counter()
for l in sys.stdin:
    m=json.loads(l)
    if m.get("reason")!="compiler-message" or m["message"].get("level")!="warning": continue
    cd=m["message"].get("code"); c[cd["code"] if isinstance(cd,dict) else str(cd)]+=1
print(sum(c.values())); [print(v,k) for k,v in c.most_common()]'
```

Bin target:
- `missing_errors_doc` (23) / `missing_panics_doc` (3) — add real `# Errors`
  / `# Panics` sections: `bsp.rs:501,617,668`, `ipc.rs:33,110,198`,
  `keybindings.rs:275`, `pty.rs:53,100`, `ring.rs:25,128`,
  `session.rs:52,522,880,939,1209,1273,1349,1374,1901`, `sink.rs:268,290,294`.
  Describe the actual failure (e.g. `create_new_tab` → pty/openpt errors;
  `stash_active_pane` → `String` reason "no pane to stash"), not "may fail".
- `too_many_lines` (13) — split along existing seams, do NOT reformat to duck
  the count: `session.rs:1901 render_frame` (343: bar pass / pane blit /
  overlay+cursor tail are already three steps, and `blit_pane_row` is now a
  module fn), `session.rs:2321 dispatch_control_command` (328: one arm-body
  per `ControlCommand`, the dispatch table should be a `match` over parsed
  commands calling per-feature handlers), `session.rs:1626
  handle_mouse_event` (243: tab-bar hit-test, divider drag, pane drag),
  `parser/mod.rs:154 parse` (396 — state machine, split per state),
  `vte/mod.rs:903 csi_dispatch` (491 — group by sequence family),
  `main.rs:187 main` (485 — setup vs event loop vs keybind apply),
  plus `vte/host.rs:274`, `simd.rs:142`, `copy_mode.rs:175`,
  `keybindings.rs:304`, `osc_7501.rs:221`, `vte/mod.rs:554,680`.

`--all-targets` extras (test code, mostly mechanical; `cargo clippy --fix
--all-targets --allow-dirty` handles `uninlined_format_args` (41),
`unreadable_literal` (33), `assert_is_empty` (12), `similar_names` (23) —
review every hunk):
- casts in tests: `vte/tests.rs:1075,1419` (`Viewport::new(... as u16)` →
  `geom::cells`), `vte/graphics.rs:430,441` (`MAX_IMAGES as u32` →
  `u32::from(...)`), `ring.rs:177`, `session.rs:2890` (`i as u32` from a
  non-negative loop index).
- `session.rs:3934,4827` `large_stack_arrays`: `let mut buf = [0u8; 65536]`
  in tests — shrink to a page-sized buffer or box it.
- `geom.rs:618` `manual_assert_eq`: use `assert_eq!(area, 0)`.

### 3. Follow-ups found while fixing, not yet done

- **One truthful full-repaint verb.** `invalidate_all_panes()` already sets
  `damage.mark_all` + `tab_bar.mark_dirty()` + `needs_render = true`, yet
  ~20 call sites repeat parts of it (`flip-split`, `swap-pane`,
  `open_choose_tree`, stashing paths). Collapse the repeats; several
  `needs_render = true` lines after `invalidate_all_panes()` are dead.
- **`handle_click` never returns `TabBarAction::CloseTab`** — the close hit
  target is unreachable from the mouse. Either wire it or delete the variant.
- **Row-scoped overlay erase.** Closing choose-tree repaints the whole
  screen; a rect-scoped `force_reemit` over the old panel bounds would avoid
  a full redraw on every modal close.
- **Debug-only invariant** that no pane write lands on the chrome row
  (`debug_assert` in `blit_pane_row`), to keep cause (2) from returning.
- `TabBar::row(screen_rows)` now just projects `ScreenLayout`; callers should
  use `Session::tab_bar_rect()` so the accessor can go.

## House rules (they bit us before)

- Never silence a lint with `#[allow]`/`#[expect]`; fix the model or the
  arithmetic. `#[allow]` additions should be treated as a failed task.
- Efficiency is a hard constraint: no `trait Feature` registries, no dyn
  dispatch on hot paths, latches instead of queues, zero idle cost.
- Layout math belongs in shared algebra (`geom.rs`, `bsp.rs`), never inline
  `rows - 1` / `x + 1 .. right - 1` at a call site.
- Do NOT run global `cargo fmt` — the tree is not rustfmt-clean and it
  produces thousand-line noise.
- Do NOT commit: `PKGBUILD`, `benchmarks/results/vtebench_ab.csv`,
  `benchmarks/results/*.dat`, `.pi/`, `.worktrees/`, `package-lock.json`
  (all currently dirty/untracked in this working tree — leave them).
- Commit with `git add src/` (or the specific files), never `git add -A`.
