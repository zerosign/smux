# 64. OSC / Terminal Protocol Coverage Matrix & Gap Plans

> Question answered: for every notification/state/protocol sequence discussed in
> the "prompt nudge" research (OSC 9/777/99/7501/133/52/633/1337, Sixel/Kitty,
> tmux pass-through), where does `smux` actually stand — **fully**, **partially**,
> **not implemented**, or **rejected by policy** — verified from code, not docs.
> Every gap plan states the exact propagation path (struct → file → lifecycle) so
> implementation has no ambiguity.

Legend: **Ingest** = parsed from child PTY · **State** = durable per-pane model ·
**Action** = user-visible effect · **Evidence** = file verified this session.

---

---

## 0. Host Policy: foot-first (recorded 2026-12-02)

`smux`'s designated host terminal is **foot** (docs/README pairing section).
Protocol work is therefore gated by a two-prong rule:

> **Implement only what (a) foot natively consumes when we re-emit to it, or
> (b) surfaces through smux's OWN UI (badges, copy-mode, IPC, relabeled as
> smux features). Host-facing protocols whose consumer foot lacks are
> rejected, not "implemented for completeness."**

Consequence: the "host capability sniff" seams (`host_supports_kitty_graphics`
etc.) are *future-proofing seams only* — today they describe foot.

### foot-side consumer evidence (verified against the workspace foot checkout)

| Sequence we might emit outward | foot consumes? | Evidence |
|---|---|---|
| OSC 9 (text notify) | **YES** | `foot/osc.c:1383` (`case 9:` iTerm2-style) |
| OSC 99 (kitty desktop notify) | **YES** | `foot/osc.c:1512` (`kitty_notification`) |
| OSC 777 notify | **YES** | `foot/osc.c:1679` |
| OSC 52 clipboard | **YES** (set; read gated by `setClipboard`/`osc52` config) | `foot/osc.c` OSC 52 handler |
| Sixel DCS | **YES** (foot's only graphics protocol) | `foot/vt.c` sixel engine |
| OSC 133 semantic prompt | **YES** (foot shell-integration jump marks) | foot TERMINOLOGY |
| **OSC 7501 program status** | **NO** (draft; no foot implementation) | grep: no 7501 in foot/osc.c |
| **Kitty graphics APC** | **NO** (deliberately not implemented upstream) | foot docs |
| **OSC 633 / OSC 1337** | **NO** (VS Code / macOS iTerm2) | n/a |

**Effect on this doc:** plan item G4 (7501 host relay) is **rejected R6**;
G3 (IPC attention push) is **rejected R7** (see §0.1); everything else in §2
survives because it is either foot-native (G1) or smux-surface-only (G2a/G2b).

---

## 0.1 Architecture Policy: smux-as-is (no client/server protocol surface)

`smux` is a **clientless, sessionless single binary** (docs/19/39). Applied as
a protocol gate:

> **No new protocol may require persistent protocol-level sessions —
> subscriptions, streaming commands, attach/detach semantics, or any
> server-managed client state.** External integration stays within the
> existing control plane shape: one command → one JSON reply → connection
> closed (docs/40), or pure PTY-stream sequences.

Boundary note: the existing Unix-socket control plane (`list-tabs`,
`split-h`, …) *stays* — one-shot commands are how smux is used "as it is".
What this policy forbids is extending it into pub/sub: the moment waybar/niri
needs a *live stream*, smux would owe subscriber lifetimes, backpressure,
and reconnect semantics — i.e., become a server with clients. Polling
`list-tabs` from outside costs one line-delimited command; freshness is the
poller's concern, not a protocol we must grow.

**Effect on this doc:** G3 (IPC attention push stream) → rejected as R7.
The attention *data* it would have carried is already exposed statelessly
via `list-tabs`/`list-tree` `"attention"` fields (docs/62, shipped).

---

## 1. Coverage Matrix

| Protocol | Ingest | State | Action | Verdict | Evidence |
|---|---|---|---|---|---|
| **OSC 0/2** title | ✓ | `HostBridge.title` | window-title synthesis + attention attribution ("tab N · title") | **FULL** | `host.rs`, `session.rs::update_host_window_title` |
| **OSC 7** cwd | ✓ | `HostBridge.cwd` | `active_pane_cwd()` → new splits/tabs inherit directory | **FULL** | `host.rs`, `session.rs:655` |
| **OSC 8** hyperlinks | ✓ | `CellExtras.hyperlink_cells` sidecar | renderer re-emits OSC 8 per damaged cell to host | **FULL** | `extras.rs`, `simd.rs` |
| **OSC 9;4;…** progress | ✓ | `osc9_progress` | mirrored to host while pane active | **FULL** | `host.rs:143` |
| **OSC 9;** *text* notify | ✓ | `HostEvent::Notification` | attention pipeline (host re-emit w/ attribution) | **FULL** (docs/62) | `host.rs` 9-arm |
| **OSC 22** pointer | ✓ | event | forwarded to host | **FULL** | `host.rs` |
| **OSC 10/11 `?`** | ✓ | — | RGB replies (dark/light detection, no blocking) | **FULL** (as terminal) | `host.rs:356` |
| **OSC 99** kitty notify | ✓ 2-stage slot | `KittyNoteState` | attention pipeline | **FULL** (docs/62) | `host.rs` 99-arm |
| **OSC 777** notify | ✓ | event | attention pipeline + pane attribution + sanitization | **FULL** (docs/62) | `host.rs`, `session::attention_seq` |
| **BEL** | ✓ | `bell_latched` (level) | routed by focus: BEL-to-host / silent-ack / tab badge | **FULL** (docs/62) | `vte/mod.rs execute`, `sixel`-era drain |
| **DCS Sixel** | ✓ extent via `PaintCursor` | `SixelState` overlay | forwarded + damage-driven erase lifecycle | **FULL** (docs/63) | `vte/sixel.rs` |
| **DCS XTGETTCAP** | ✓ | — | TN/RGB/Tc/Sync replies | **FULL** (as terminal) | `dcs_apc.rs` |
| **CSI 6n CPR** | ✓ | — | live cursor reply (crossterm boot depends on it) | **FULL** | `vte/mod.rs:1206` |
| **OSC 7501** status | ✓ base64 title/msg capped | `PaneRecordStore` | badges + choose-tree + IPC fields | **PARTIAL** — auto-clear on shell prompt never wired (`on_shell_prompt_or_exit`: zero callers) | `osc_7501.rs`, grep-verified |
| **OSC 133** semantic prompt | ✓ (A/B/C/D;exit recorded) | `semantic_prompts` ≤256 | **no consumer at all** | **PARTIAL** (ingest-only, dead state) | `host.rs` 133-arm, grep-verified |
| **OSC 52** clipboard | SET from child: **dropped**; query: empty reply (lie, by design) | — | only *outbound*: copy-mode → host | **PARTIAL** | `host.rs:327`, `clipboard.rs` |
| **APC Kitty graphics** | parsed; host-sniff gate | event | forwarded only on kitty-capable hosts; foot → dropped | **BY-DESIGN PARTIAL** (no transcode) | `dcs_apc.rs` |
| **OSC 633** VS Code | ✗ | — | — | **REJECTED** (R1) | — |
| **OSC 1337** iTerm2 notify/image | ✗ | — | — | **REJECTED** (R2) | docs/62 §2.4 |
| **`DCS tmux;` pass-through** | ✗ (unknown DCS → swallowed) | — | — | **REJECTED** (R4) | grammar-verified |
| IPC attention | — | `prev_attention` diff exists | pull-only (`list-tabs`/`list-tree` fields, shipped) | **FULL-as-designed**; push stream rejected R7 (§0.1) | docs/62 §2.4 seam |
| `notify-send` fallback | — | — | — | **REJECTED** (R3) | docs/62 |

---

## 2. The real gaps worth planning (after §0/§0.1 filters)

G1 (52 relay) and G2 (133 + 7501 wiring) are **inconsistencies we already
created**: we now have an attention pipeline and semantic-prompt ingestion but
disconnected tails. G3/G4 survive only as sketches — rejected by policy.

### G1 — OSC 52 SET relay (child → host clipboard)

**Problem:** `nvim`, `tmux`-aware tools, and agents inside a pane do
`OSC 52;c;<b64>` to copy. Today smux drops it; the user must reach for mouse
copy-mode. Ironically smux *is already* a producer of that exact sequence
(`clipboard.rs::make_osc_52_wayland`) for copy-mode.

**Design (contract-first):** new `HostEvent::ClipboardSet(String /*b64*/)`:
- `host.rs` 52-arm: valid `c`/`p`/`clipboard` target + parsable b64 length cap
  (reuse the 7501 `max_decoded_len` discipline, ≤ 256 KiB) → push event.
  Malformed/oversized → drop (never forward partial).
- `session.rs` attention-adjacent drain: re-emit verbatim to host inside the
  frame (same path as PointerShape — event classes table gains a row: this is
  an *egress-only, stateless* event, NOT attention).
- **Query (`?`) stays the empty reply lie** — forwarding reads needs
  async host→PTY reply routing AND hands any child your real clipboard:
  rejected (R5).

**Pros:** agent/editors copy-out works through the mux; zero new structs;
foot-side permission model still applies (it is the one talking to Wayland).
**Cons/Risks:** silent clipboard overwrite vector from any child → mitigate
with config seam `clipboard.relay = off|on` (default **on**, matching foot's
own default, but the seam exists for paranoid hosts); clipboard spam under
yank-loops → cap one ClipboardSet per frame (last-wins, latch philosophy).
**Propagation footprint:** `host.rs` (+arm), `HostEvent` (+1 variant),
`session.rs` (+1 match arm, presentation class), docs/57 (+row), tests:
vte dispatch test + frame-byte assertion. **Effort: S.**

### G2 — OSC 133: wire the dead state to the two features it already feeds

**2a. 7501 auto-clear (closes G2-PARTIAL badge staleness, one call):**
The spec's promise is "a shell prompt ending a program's claim on attention."
`PaneRecordStore::on_shell_prompt_or_exit` exists and is untested-by-use.
- `host.rs` 133-arm: on kind `A` (prompt start) *at cursor row past the last
  recorded output*… no — keep it dumb: any `133;A` ⇒ `status_store.on_shell_prompt_or_exit()`.
  The OscHandler already holds `status_store` — this is a one-line wiring.
- Badge staleness disappears: terraform `blocked` clears when the shell prompt
  returns even if terraform never sent `state=idle`.
- **Cons:** apps that emit 133 without 7501 (plain shell integration) — no-op,
  safe; multiple sub-records — the existing function already implements the
  correct retention rules (Done/Error survive).
**Effort: XS. Test:** feed `7501 blocked` + `133;A` → badge gone.

**2b. Prompt jump (real UX, larger):**
`semantic_prompts` gives absolute-row boundaries; the copy-mode machinery
already converts viewport↔abs rows and the ring stores cells.
- Keybinds: `Ctrl+b ]` / `Ctrl+b [` clash with paste/copy-mode → use
  `Ctrl+b '` (next prompt) / `Ctrl+b "` (prev) — tmux has no claim on it.
- Propagation: `Session::jump_prompt(dir)` → reads active pane
  `grid.host().semantic_prompts()`, maps abs row → viewport row (existing
  `viewport_row_to_abs_line` inverse), sets `copy_mode.cursor_row/scroll_offset`
  (the exact plumbing `n`/`N` search already uses — mirror that code path).
- Exit-code display: `133;D;<code>` already stored — surface "last command
  exited N" in the status line when code ≠ 0 (data source exists; render-side
  one-liner in tabbar/status).
**Pros:** the killer integration the paste's "smart scrolling / command
navigation" describes; reuses 100% existing lifecycle. **Cons:** only works in
shells with 133 integration (fish/zsh15/bash5.1 with `OSC 7` too — we already
parse it, so the two features co-occur); needs a scrollback-visible rule.
**Effort: M.** Tests: prompt list built from fed streams; jump clamps at
boundaries; exit badge.

### ~~G3 — IPC attention push stream~~ → REJECTED as R7 (§0.1)

Design sketch retained for the record only (would need: `events` command
upgrading a connection to a stream; `SocketId→Sender` registry; last-wins
pending-frame backpressure; subscriber lifetime across tab close). Rejected
because those three bullets are, precisely, client/server machinery — and
the state it would carry is already readable one-shot via `list-tabs`
attention fields (docs/62).

### ~~G4 — OSC 7501 host relay~~ → REJECTED as R6 (foot-first policy)

Kept here as a design sketch only: if a 7501-consuming host ever ships, the
implementation is one `ClipboardSet`-class egress event re-emitting the
normalized record with base64 caps. Until then foot discards it — emitting
"for completeness" violates §0.

## 3. Rejections (explicit, with reasons — *not* oversights)

| # | Item | Reason |
|---|---|---|
| R1 | OSC 633 | VS Code-only semantics; apps gate on `$TERM_PROGRAM=vscode` which we (correctly) never set. Implementing = impersonating a host we aren't. |
| R2 | OSC 1337 | macOS focus-steal/bounce; no Linux analogue (docs/62 §2.4 already records). |
| R3 | `notify-send` subprocess fallback | subprocess per event breaks the zero-daemon/efficiency pillars; foot natively eats OSC 777/9/99 (§0) — the OSC relay IS the notification path. |
| R4 | `DCS tmux;…` pass-through | apps only emit it when `$TMUX` is set — we deliberately don't; raw pass-through would also bypass grid/attention semantics (the opposite of our architecture). If someday needed: decode-double-esc → dispatch inner OSC *through our own parser*, never raw forward. |
| R5 | OSC 52 query relay | needs async host→PTY reply plumbing AND lets any child read the real clipboard (prompt-injection exfil). Empty reply (status quo) is the safe lie. |
| R6 | OSC 7501 re-emit to host | **foot does not implement 7501** (§0 evidence) — host-facing emission with no consumer violates the foot-first policy. Design sketch retained above G4 for a hypothetical future host. |
| R7 | IPC attention push stream (pub/sub) | §0.1: persistent subscribers = smux becoming a server with clients. Stateless one-shot `list-tabs`/`list-tree` attention reads (shipped) cover the same consumers; cadence belongs to the poller. |

---

## 4. The reusable recipe (how to propagate any new OSC, zero ambiguity)

Every sequence that touches the user eventually flows through the same five
stations; a new protocol is complete only when all relevant ones exist:

```
1. PARSE     host.rs / modes.rs dispatch arm         (wire grammar; caps; sanitization)
2. STATE     HostBridge field OR CellExtras sidecar  (level-latch > queue; bounded)
3. CLASSIFY  presentational vs attention vs egress   (session drain table)
4. SURFACE   frame bytes / badge / IPC one-shot read (derived per frame, never stored truth)
5. RECORD    docs/57 row + matrix here + tests       (vte dispatch test ⇒ E2E byte assertion)
```

## 5. Sequencing & effort

| Order | Item | Effort | Depends | User-visible payoff |
|---|---|---|---|---|
| 1 | G2a 7501 auto-clear wiring | XS | — | stale badges vanish (correctness) |
| 2 | G1 OSC 52 relay | S | — | nvim/agents copy-out works |
| 3 | ~~G3 IPC attention push~~ | — | rejected R7 | `list-tabs` polling covers it (§0.1) |
| 4 | G2b prompt jump + exit | M | G2a nice-to-have | tmux-class shell integration (foot itself shows 133 marks are meaningful) |

**G4 removed from the plan** (now R6): the sequencing list contains no
host-facing item that foot cannot consume.

Tests per item are specified inline; matrix rows move from PARTIAL→FULL in
§1 as each lands. Update this doc in the same commit that changes a row — the
matrix is the contract record.
