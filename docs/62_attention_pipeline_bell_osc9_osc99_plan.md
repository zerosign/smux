# 62. Attention Pipeline (Bell, OSC 9/777/99) — E2E Flow Audit & Plan

> Question answered here: when a CLI (opencode waiting on input, a build script
> `printf '\a'`) needs attention, how does that travel pane → smux → user, and
> does the CURRENT flow structure support it, or is the flow itself the defect?

---

## 1. E2E audit of the current flow (verified in code, 2026-12-01)

```
INGEST (per pane)                     DRAIN (per frame)                    EGRESS
parser → VteDispatcher                session.rs render() ~2007            host stdout (foot)
├─ execute(0x07 BEL) ─► DROP (no-op)  ┌──────────────────────────────┐
├─ osc 777;notify ────► HostBridge.pending_events  │  DRAINS ACTIVE PANE ONLY │──► re-emit OSC 777 ─► foot pops
├─ osc 9;4;… ─────────► host.osc9_progress         │  (Sixel/PointerShape:     │
├─ osc 9;text ────────► DROP (parse mis-scoped)    │   correct per-pane-only)  │
├─ osc 99 ────────────► no branch → DROP           └──────────────────────────┘
└─ osc 7501 ──────────► pane.program_status  ──►  urgency_score()/most_urgent_state()/
                                                   format_status_badge()  ──►  NO CONSUMER
                                                   (dead code; tabbar items = (id,title) only)
```

Host-side truth (workspace `foot` checkout): foot implements **OSC 9** (`osc.c:1383`,
iTerm2-style notify; ignores the ConEmu `9;4;…` numeric form), **OSC 99** Kitty
notifications (`osc.c:1512`), **OSC 777** (`osc.c:1679`), and `bell.urgent` config
(`config.c:1217`, **default off**). So the host is more capable than smux's ingest.

### Findings

| # | Finding | Class |
|---|---|---|
| F1 | **BEL is swallowed in the VTE hot path** (`vte/mod.rs:807 b'\x07' => {}`). The universal fail-safe never reaches foot, never latches anywhere. | missing ingest |
| F2 | **OSC 9 parse is mis-scoped** to ConEmu progress only; the `OSC 9;text` notify form (iTerm2/Ghostty/Windows-Terminal, *and the form foot itself supports*) is dropped. | ingest bug |
| F3 | **OSC 99** (Kitty rich notify) has no dispatch branch — dropped despite foot supporting it natively. | missing ingest |
| F4 | **Structural defect: the `HostEvent` drain is active-pane-only.** For presentational events (Sixel, PointerShape, APC/kitty) that is CORRECT — they belong to the visible frame. But `Notification` is attention: by definition emitted when you are NOT looking. Today an OSC 777 from a background pane queues forever (late burst on focus + unbounded `pending_events` growth). | flow change required |
| F5 | **The urgency machinery already exists but has no consumer**: `urgency_score`, `most_urgent_state`, `format_status_badge` (docs 38) are dead code — `TabBar` items are `(id, title)` pairs. | revive + one contract extension |
| F6 | CSI `1t/5t` (raise/de-iconify) and `OSC 1337` are not handled — and on Wayland (foot + Niri) the compositor forbids programmatic raise/focus-steal, so handling them would be dead weight. | policy: document as intentional drops |

**Answer to "is the current flow itself the problem?"** — Mostly no; one structural fix yes:
the single `pending_events` drain conflates **presentational** events (must stay
active-pane-only, tied to the composed frame) with **attention** events (must fire
for *all* panes, immediately, enriched with pane attribution the host cannot know).
Splitting the drain by event class is the one flow change. Everything else is
additive inside existing boundaries: `HostBridge` already owns per-pane host state
with a proven latch pattern (`take_sixel_cleared()`), and the 7501 urgency layer
just needs its missing consumer wired.

---

## 2. Design: one Attention concept, two delivery classes

Normalization happens at **ingest** (VTE → HostBridge), delivery policy at the
**drain** (Session), visualization at **presentation** (TabBar). No new component.

### 2.1 Delivery classes (the flow split)

| Class | Events | Rule |
|---|---|---|
| **Presentational** | Sixel, PointerShape, ApcForward | unchanged: active-pane drain inside the frame (they are frame-scoped) |
| **Attention** | Notification (777/9/99), Bell | new all-pane pass every frame, independent of what is visible |

Attention delivery rules:
- **Notification** (777, OSC 9 text, OSC 99 u>0): re-emit `OSC 777;notify;<title>;<msg>` to the host **immediately, from any pane**, enriched with pane attribution smux uniquely knows: `title = "tab {n} · {pane title}"` (pane title = existing `HostBridge.title` from OSC 0/2, fallback process name from the existing `get_pane_process_name`). No latching, no focus rules — desktop notifications are location-independent. This also fixes the F4 queue leak.
- **Bell**: focus-dependent by nature.
  - Pane **was already active** when the BEL arrived → forward raw `\x07` to host (foot applies the user's own `bell.urgent`/beep policy).
  - Pane **is background** → latch only (no host output); the badge layer surfaces it.
  - Pane **just became active** → consume latch silently, do NOT replay an old BEL (focus visiting is the acknowledgment; tmux clears flags the same way).
  - Latch storage: `HostBridge.bell_latched: bool`, set in `execute(0x07)` — one byte-store on a cache line already hot for that pane; ingest cost ≈ 0, ASCII fast paths untouched. "Just became active" detected with one `prev_active: (tab_idx, pane_id)` field on Session compared at drain — no clearing calls scattered across the ~8 `active_pane_id =` assignment sites.

### 2.2 Badge derivation (revives F5, one real contract change)

Per tab, per frame, as a pure function of pane state (no new persistent fields,
no drift):

```
tab_attention(tab, active_pane) = max over panes of:
    Bell       if pane.bell_latched && (tab,pane) != active     // score 5
    ∪ existing urgency_score(pane.program_status.most_urgent_state())  // Blocked 5 > Error 4 > Done 3 > Working 2
```

`TabBar` item contract extends from `(id, title)` to a small struct
`TabItem { title: String, badge: Option<char> }` (or a parallel `Option<AttentionBadge>`
arg — decide at implementation; NOT smuggling state through title strings).
Badge glyphs reuse the docs 38 set already produced by `format_status_badge()`
(⚠/✗/✓/⏳ + a new ● for bell). Inactive-tab items paint the badge with the
existing `theme.overlay_stashed_badge`-style warm color slot (add one theme field
`attention_badge`, all six presets — theme engine contract from docs 54).

### 2.3 Ingest normalization (pure additions to `OscHandler::dispatch`)

| Sequence | Parse rule | Normalizes to |
|---|---|---|
| `OSC 9;text BEL` | payload does **not** start with `4;` → notification (mirrors foot's own `9;N;…`-numeric vs text disambiguation exactly); `4;`-prefix keeps today's progress behavior untouched | `HostEvent::Notification { title: "", msg: text }` |
| `OSC 99;i=..:u=..:d=..:p=..:t=..` | minimal field parser (colon-separated `k=v` pairs, two-stage `99;i=x:d=..` + `99;i=x:p=..` both accepted): `u`=urgency level gate (>0), `d`=title, `p`/`t`=message | same |
| `OSC 777;notify;t;m` | already done | same |
| BEL | latch (§2.1) | `bell_latched` |

Reuse decision: **`HostEvent::Notification` already exists end-to-end** — we extend
producers and the drain, not the event enum's shape. Only new enum member:
none (bell is a latch flag, not a queue item — queues would grow unboundedly on
`yes | awk`-style bell floods; a latch is O(1) and idempotent by construction).

### 2.4 Explicit non-goals (documented policy, not silence)

- `CSI 1t / 5t / 6t-family raises`: dropped — Wayland focus policy; record in docs/57.
- `OSC 1337 *` (iTerm2): dropped — macOS-only semantics; record in docs/57.
- `notify-send`/`wl-notify-send` external synthesis: deferred; OSC 777 re-emit already reaches foot's native path with zero subprocess cost (matches the efficiency pillars).
- Per-pane notification rate-limiting: only if a real flood case appears (latches already cover the noisy one).
- IPC attention push to `smux sock` consumers (docs 40 waybar integration): natural next consumer of `tab_attention`; noted as seam, not built here.
- Config keys (bell forward on/off, badge glyphs): seam exists (`HostBridge` policy funcs), but v1 ships sane defaults, no config surface.

---

## 3. Contract changes (explicit)

| Boundary | Change | Impact on consumers |
|---|---|---|
| `HostBridge` | + `bell_latched: bool` (+ `take_bell()` matching `take_sixel_cleared()`); +2 OSC producers pushing existing `HostEvent::Notification` | additive; reset-on-RIS/clear paths must include the flag (one line in `clear_on_reset`-adjacent code) |
| `VteDispatcher::execute` | `\x07` arm: store latch | hot path: +1 byte store per BEL, no allocation, ASCII paths untouched |
| `Session::render` | split drain: presentational (unchanged, active pane) + attention pass (all panes) + `prev_active` field | moves ~15 lines into a function `drain_attention(tab, frame)`, kills the F4 leak (queue now always emptied) |
| `TabBar` items | `(id,title)` → `TabItem { title, badge }` | the only true contract change; 2 call sites (session title-sync + tabbar draw/format). Deliberate: presentation input, not title smuggling |
| `Theme` | + `attention_badge: u32` per preset | 6 presets, mechanical |
| docs/57 | new “Attention & notification sequences” table incl. dropped sequences + rationale | doc-only |

Lifecycle impact walk-through (bell, background pane):
`app writes \a → child PTY → parser → execute() latch=true → render frame →
attention pass sees pane≠active → no host output → tab_attention max() picks
Bell → TabItem badge ● on inactive tab → user switches tabs/pane →
drain sees pane==active but prev_active changed → take_bell() clears,
no BEL replay → badge gone same frame (derived, not stored).`

## 4. Tests

- `vte`: `osc 9 text → Notification`, `osc 9;4 → progress only`, `osc 99 i/u/d/p → Notification`, `osc 99 two-stage`, `BEL latches`, `RIS clears latch`.
- `session`: background-pane notification re-emitted with enriched title while another pane active; active-pane BEL emits `\x07`; background BEL emits nothing; focus-arrival consumes silently; bell flood = one latch, no queue growth (assert `pending_events.len()` bounded).
- `tabbar`: badge glyph painted for inactive tab with latched Bell / Blocked-7501 priority.

## 5. Commit sequence (bisectable)

1. `feat(vte): normalize OSC 9 notify + OSC 99 into Notification events` — ingest only (F2/F3), safe alone since active-pane notifications already work.
2. `feat(vte): latch pane bells instead of dropping them` — F1, latch only.
3. `refactor(session): split presentational vs attention drains, all-pane attention pass with pane attribution` — F4 flow fix + notification/bell policy (§2.1).
4. `feat(tabbar,theme): per-tab attention badge from latches + 7501 urgency` — F5 revival, the contract change.
5. `docs(57,62): attention sequence support matrix and Wayland drop policy` — F6 documented.

## 6. Implementation Status (branch `feat/attention-pipeline`)

All five commits landed; 132/132 tests (2 vte-ingest sets + 1 tabbar badge + 1
session E2E covering all four bell routes, attributed background notification,
queue starvation fix, and badge vanish-on-visit).

Deviations from this plan, deliberate:
- **Active-tab badges are allowed** for hidden splits: §2.2 suppressed "the
  watched pane", and the layout layer stays deliberately dumb (badge suppression
  lives only in `tab_attention_badges` derivation, never in `TabBar`). A split
  hidden by zoom in the visible tab is a real blindness case; suppressing at the
  tab level too would have been a second, silent policy in a presentation
  component.
- **OSC 99 `u` (urgency) is parsed past, not acted on** — matches foot, which
  notifies regardless of urgency level; keeping the field would be speculative.
- **First-render frame**: `prev_active_key == None` counts as "watched", so a
  BEL from the initially active pane forwards instead of vanishing.

Branch-count reduction pass (post-review): badge fold via `Option::max` chains
(no per-pane candidate Vec allocations), `match (kind, done)` for OSC 99,
linear OSC 9 arm, single `paint_badge` helper (draw branches had duplicated the
8-line block verbatim), and the hidden-pane drain writes `frame_buffer`
directly (disjoint-field borrows — the staging `Vec` was unjustified).

## 7. Merge Verification (2026-12-01)

Merged to master (ff of attention + selection, rebase-then-ff; combined tree
133/133 tests). vtebench A/B via `benchmarks/bench_vtebench_ab.py`, pre-merge
build vs merged master, 2 paired rounds: **12/12 PASS**, max regression +2.1%
(dense_cells, noise), improvements on `unicode` (-5.4%) and `light_cells`
(-7.4%). The per-frame attention pass (all-pane drain + tab_attention fold)
is measurement-free at this scale, as designed.

## 8. Post-Merge Audit Finding (same day) — Background Wake Bug, Fixed

`handle_pty_read` set `needs_render` only when the reading pane lived in the
**active tab** (grid-correct, attention-wrong): notifications/bells from
background tabs never woke the drain until a tab switch — the exact late-burst
this feature exists to eliminate — and **stashed panes** (docs/54, the prime
background notifiers) never woke it at all and were not iterated by the drain.
The pre-merge E2E missed it: both its panes shared the active tab.

Fix: any pane read (tabs or stash) wakes the render; the attention pass now
also drains stashed panes (notifications attributed `stashed #N · …`,
presentation/bell state consumed instead of queueing). Cost is bounded by
existing machinery: unchanged rows SIMD-skip, kinetic governor caps 125 Hz,
no-op frames emit no 2026 framing. Regression test drives `handle_pty_read`
itself for both cases. Combined suite: 134/134.
