# 63. Sixel Overlay Lifecycle — Stale Album Art Under Multiplexed Diffing

> Reported by: rmpc under `smux` — album art persists over playlist/list
> rows after song changes; stray background blocks near the image area.

## 1. Root Cause (two diff layers, one blind spot)

`rmpc` erases its album art by **overpainting the area with spaces**
(`rmpc/src/ui/image/mod.rs::clear_area` — no graphics-specific erase).
On bare `foot` that works because foot attaches sixel pixels to cells:
writing a plain cell over them deletes them.

`smux` captures the Sixel DCS, forwards it to the host, and **never writes
the grid** — those grid cells remain whatever they were (blanks). When the
app's clear arrives:

```
app spaces -> grid ' ' -> grid was ' ' -> front == back -> SIMD diff skips
             -> ZERO bytes to foot -> pixels stay forever
```

Both rmpc and `smux` diff, but against different "previous frames": rmpc's
diff knows the art existed (it drew it); `smux`'s diff has no model of
host-side pixels at all. The multiplexer became a second copy of screen
truth, blind to the layer it passed through.

## 2. The Contract: `SixelState` owns the pane's graphics lifecycle

New module `src/vte/sixel.rs` — one state machine per pane, inside
`HostBridge` (replacing three loose fields):

```
                 arm_from_payload(rect)
 Disarmed ───────────────────────────────► Armed { overlay: Option<Rect> }
    ▲                                          │
    │ note_screen_clear (ED2 / alt-screen /    │ every render: grid-damaged
    │ mode switch): overlay dropped,           │ rows crossing the overlay
    │ cleared_latch raised once                │ force re-emission
    └──────────────────────────────────────────┘ disarm() on scroll region ops
```

- **Arming**: at DCS capture, `image_pixels()` reads the image size from the
  stream — authoritative DECGCR header `"1;1;W;H` (chafa/rmpc always emit),
  else a conservative paint-run measure (columns/bands × 6px). Over-counting
  is safe (redundant re-emission); under-counting is not.
  `CellPx::cover_rect` converts px → cells and clamps to the grid.
- **Forcing**: the session blit, for each **damaged** row intersecting the
  overlay, marks the covered screen cells `SENTINEL` in the compositor's
  back buffer (`Compositor::force_reemit`, the surgical sibling of
  `invalidate_sixel`) — front ≠ back → bytes go out → foot deletes pixels.
  Damage-driven forcing means the frame that *draws* art never wipes it.
- **Disarm paths**: scroll region ops (`finish_scroll_damage`), screen
  clears (`note_screen_clear` → also raises the existing full-invalidation
  latch), RIS (default rebuild). A new image re-arms with its own rect.

### 2.1 Estimating the image envelope from the stream (`vte/sixel.rs`)

The overlay rect needs one question answered: *which cells might carry
pixels?* No pixel decode is required — only the envelope. Two sources, in
trust order:

1. **Declared — DECGCR raster header** `"<nx>;<ny>;<wpx>;<hpx>` at payload
   start. chafa (hence rmpc) always emits it; fields 3/4 are authoritative.
   A *malformed* header still returns `None` rather than falling through:
   measuring header bytes as graphics would be confidently wrong.
2. **Measured** — two collaborating pieces, one byte stream:
   - `sixel_ops(payload)` borrows the payload and yields `SixelOp` tokens
     (DEC grammar lives *here* and nowhere else): `!N<char>` becomes one
     `Paint(N)` — and only if a real graphic char follows the count, so
     `!12$` keeps its `$`; `#reg[;comp...]` GCO color parameters (including
     `;`-digit continuations) are absorbed as a single `Control` token.
   - `PaintCursor` folds tokens into an envelope via `apply(op)` —
     `paint` / `carriage_return` / `next_band` / `stack_band` — with no raw
     byte handling, so it can never misread a parameter as pixels.

   | stream token | op | cursor effect | geometry |
   |---|---|---|---|
   | `?` / `0-9` | `Paint(1)` | `paint(1)` | one 6px column |
   | `!N<char>` | `Paint(N)` | `paint(N)` | N columns (repeat) |
   | `$` | `CarriageReturn` | `carriage_return()` | rewind, same band |
   | `-` | `NextBand` | `next_band()` | rewind + stack band |
   | `+` | `StackBand` | `stack_band()` | stack band, keep column |
   | `#…` params / ESC / ST | `Control` | — | no envelope effect |

   `extent_px()` converts the envelope at sixel's fixed raster rate:
   `widest × 6px` by `(stacked_bands + 1) × 6px` — first band implicit.

**Why every ambiguity resolves toward over-counting:** the overlay is only
ever consumed by forced re-emission. A too-wide rect costs a few redundant
cells (terminal redraws what it already shows — invisible). A too-narrow
rect *misses an erase* — exactly the stale-art bug this doc exists to fix.
Hence: `paint()` tracks the max immediately (so `+` cannot lose a wide
band) and trailing `+` bands count. GCO precision was affordable once the
lexer owned the grammar: palette digits no longer over-count at all, while
unknown controls still fall to the safe (wide) side. Known deliberate gap:
interlaced output (`P1=1|2`) doubles effective band height — chafa never
emits it; if some future client does, multiply `stacked_bands` at the DCS
param level, not inside the cursor.

Pixel→cell conversion is *not* here: `CellPx::cover_rect` owns that
(it already owned every other px↔cell formula).

## 3. Placement Decisions (navigation map)

| Concern | Owner | API |
|---|---|---|
| Wire format size parsing | `vte/sixel.rs` | `image_pixels()` = declared ∨ measured |
| Sixel DEC grammar (token lexing) | `vte/sixel.rs::sixel_ops` | `SixelOp` over borrowed payload, no index bookkeeping |
| Sixel cursor movement envelope | `vte/sixel.rs::PaintCursor` | `apply(op)` / `paint` / `carriage_return` / `next_band` / `stack_band` / `extent_px` |
| px ↔ cell geometry | `bsp::CellPx` | `cover_rect()` |
| pane-local → screen mapping | `bsp::Rect` | `translated()`, `clip()` |
| lifecycle + latches | `vte::sixel::SixelState` (in `HostBridge`) | `arm_from_payload`, `note_screen_clear`, `take_cleared`, `disarm`, `overlay` |
| host-side re-emission | `Compositor` | `force_reemit(rect)` |
| damage-driven enforcement | `Session::render` blit loop | reads overlay, forces intersecting damaged rows |

## 4. Known Limitations / Follow-ups

- **Scrollback viewing** (`scroll_offset != 0`): forcing skipped (pane-local
  rows don't map); live-scrolling drops the overlay instead.
- **Kitty / iTerm2 graphics** share this staleness class; `ApcForward`
  passthrough needs the same arm/force treatment with `w=`/`h=` parsing.
- Partial overwrites leave remaining pixels visible, matching the host's own
  semantics (only written cells erase) — the overlay intentionally persists
  until replaced/cleared, not consumed.
- rmpc's config-error dialog (`Other("date")` theme property) previously
  rendered at the wrong column: same historical phase-drift class as
  docs/59-60, expected to ride correctly with the VS16 fixes — retest after
  reinstall.

## 5. Verification

- `vte::sixel` unit tests: DECGCR trust, malformed header refusal, run
  measure, clamped arming, latch/disarm transitions.
- `session::attention_tests::sixel_art_is_erased_by_later_unchanged_cells`:
  E2E — art frame forwards the image; the later all-blank overwrite frame
  **must still emit** re-erasures (`ESC[10X`) over the overlay columns.
- Combined suite: 141/141; vtebench A/B pending on this branch.
