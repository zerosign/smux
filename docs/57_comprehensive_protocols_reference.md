# Document 57: Comprehensive Protocols Reference

> **Objective**: A single authoritative reference for every wire, IPC, terminal emulation, and host-integration protocol implemented in `smux`, grounded directly in the current codebase (`src/session.rs`, `src/vte.rs`, `src/parser/`, `src/osc_7501.rs`, `src/clipboard.rs`, `src/pty.rs`, `src/main.rs`).

---

## 1. Control Plane IPC Protocol (Unix Domain Socket)

### 1.1 Transport, Addressing, and Environment
- **Socket path**: `$XDG_RUNTIME_DIR/smux/smux-<PID>.sock` (or `/tmp/smux-<PID>.sock` when `XDG_RUNTIME_DIR` is unset).
- **Framing**: Line-delimited UTF-8 over `AF_UNIX` `SOCK_STREAM` (one command line terminated by `\n` -> one single-line JSON response terminated by `\n`).
- **Dispatched in**: `Session::dispatch_control_command` (`src/session.rs`), executed lock-free inside the `calloop` reactor.
- **Environment variables exported to child PTYs** (`src/pty.rs`):
  - `SMUX_SOCK` — path to the active `smux` control socket
  - `SMUX_PANE_ID` — numeric pane ID owning the child shell
  - `SMUX_TAB_ID` — numeric tab ID owning the pane
  - `COLORTERM=truecolor` — advertises 24-bit RGB support

### 1.2 Session Metadata Envelope
Commands that inspect session topology (`list-tree` / `tree`, `session` / `get-session`, and `list-panes`) include outer-window correlation metadata both at top level and nested under `"session"`:

```json
{
  "pid": 2362,
  "terminal_pid": 2360,
  "tty": "/dev/pts/0",
  "session": {
    "pid": 2362,
    "terminal_pid": 2360,
    "tty": "/dev/pts/0"
  }
}
```

| Field | Source | Purpose |
| :--- | :--- | :--- |
| `pid` | `std::process::id()` | PID of the `smux` multiplexer process. |
| `terminal_pid` | `rustix::process::getppid()` | Parent PID (outer terminal emulator, e.g. `foot`). Enables deterministic window focus on compositors like Niri (`window.pid == terminal_pid`). |
| `tty` | `std::fs::read_link("/proc/self/fd/0")` | Host PTY device path (e.g. `/dev/pts/0`). Enables title/TTY matching on compositors without PID tracking. |

### 1.3 Supported IPC Commands

| Command | Aliases | Arguments | Response Schema |
| :--- | :--- | :--- | :--- |
| `session` | `get-session` | *none* | `{"status":"ok","pid":...,"terminal_pid":...,"tty":"...","session":{...}}` |
| `list-tabs` | — | *none* | `{"status":"ok","tabs":[{"id":1,"title":"#1","active":true}]}` |
| `new-tab` | — | `[title]` | `{"status":"ok","tab_id":2}` |
| `rename-tab` | — | `<title...>` | `{"status":"ok","title":"<new_title>"}` (also emits OSC 2 host title update) |
| `select-tab` | — | `<tab_id>` | `{"status":"ok"}` |
| `close-tab` | — | `[tab_id]` | `{"status":"ok"}` (defaults to active tab; rejects closing the last tab) |
| `choose-tree` | `select` | *none* | `{"status":"ok","message":"choose-tree opened"}` |
| `list-tree` | `tree` | *none* | `{"status":"ok","pid":...,"terminal_pid":...,"tty":"...","session":{...},"tree":[{"id":1,"title":"#1","active":true,"panes":[{"id":1,"active":true,"process":"zsh","width":120,"height":39}]}]}` |
| `list-panes` | — | `[-a \| --all]` | Default (active tab): includes `id`, `x`, `y`, `width`, `height`, `active`, `bytes`, `cursor_col`, `cursor_row`. With `-a`/`--all`: includes all tabs with `id`, `tab_id`, `process`, `x`, `y`, `width`, `height`, `active`. Both include session metadata. |
| `split-pane` | — | `[-v]` | `{"status":"ok","pane_id":N}` (`-v` splits horizontally; default is vertical; inherits `active_pane_cwd()`) |
| `focus` | `focus-pane` | `<id \| title \| process>` | Resolves in order: numeric pane ID -> numeric tab ID -> tab title (case-insensitive, optional leading `#`) -> pane process name or OSC 7501 `app`/`title`. Closes `choose-tree` if open. |
| `close-pane` | — | `[pane_id]` | `{"status":"ok","closed_pane":N}` (defaults to active pane) |
| `hide-pane` | `stash-pane` | *none* | `{"status":"ok","stashed_pane":N}` |
| `unhide-pane` | `restore-pane` | `<pane_id>` | `{"status":"ok","restored_pane":N}` |
| `flip-split` | `toggle-split` | *none* | `{"status":"ok","new_axis":"Vertical \| Horizontal"}` |
| `swap-pane` | — | *none* | `{"status":"ok","message":"swapped sibling panes"}` |
| `list-stashed` | — | *none* | `{"status":"ok","stashed_panes":[{"id":N,"process":"...","origin_tab_id":T,"stashed_secs_ago":S}]}` |
| `set-theme` | — | `<theme>` | `{"status":"ok","theme":"<name>"}` |
| `send-keys` | — | `<keys...>` | Writes `<keys>` followed by `\r` to the active pane's PTY master. |

Errors return `{"status":"error","message":"<reason>"}`.

---

## 2. Terminal Emulation Protocols (Child PTY -> `smux`)

Implemented in `src/parser/` and `src/vte.rs`.

### 2.1 C0 Control Bytes & ESC Sequences
- **C0 Controls**: `\n` (`LF`), `\r` (`CR`), `\x08` (`BS`), `\t` (`HT`), `\x0e` (`SO` / G1 charset), `\x0f` (`SI` / G0 charset), `\x07` (`BEL` — **attention latch**: the emitting pane latches `HostBridge.bell_latched`; the Session attention drain forwards raw BEL when already watched, consumes silently on focus arrival, and badges background panes (docs/62)).
- **ESC Sequences (`esc_dispatch`)**:
  - `ESC ( 0` / `ESC ( B` — Designate G0 charset (`DecSpecialGraphics` vs `Ascii`)
  - `ESC ) 0` / `ESC ) B` — Designate G1 charset (`DecSpecialGraphics` vs `Ascii`)
  - `ESC c` (`RIS`) — Hard reset of grid, scroll region, pen, charsets, modes, and cursor
  - `ESC D` (`IND`) — Index (move cursor down / scroll up at bottom margin)
  - `ESC E` (`NEL`) — Next line
  - `ESC M` (`RI`) — Reverse index (move cursor up / scroll down at top margin)
  - `ESC 7` (`DECSC`) / `ESC 8` (`DECRC`) — Save / restore cursor position and pen
  - `ESC =` / `ESC >` — Application / normal keypad mode

### 2.2 CSI Sequences (`CSI ... <final>`)
- **Cursor & Editing**: `H`/`f` (CUP), `A` (CUU), `B`/`e` (CUD/VPR), `C`/`a` (CUF/HPR), `D` (CUB), `E` (CNL), `F` (CPL), `G`/`` ` `` (CHA), `d` (VPA), `I` (CHT), `Z` (CBT), `s` (SCOSC), `u` (SCORC), `J` (ED 0/1/2/3 with BCE), `K` (EL 0/1/2 with BCE), `X` (ECH with BCE), `L` (IL), `M` (DL), `P` (DCH with BCE), `@` (ICH with BCE), `S` (SU), `T` (SD), `r` (DECSTBM scroll margins).
- **SGR (`CSI ... m`) & ITU-T T.416 TrueColor**:
  - Reset (`0`), bold (`1`), dim (`2`), italic (`3`), underline (`4`), blink (`5`), reverse (`7`), hidden (`8`), strikethrough (`9`), normal intensity (`22`), no italic (`23`), no underline (`24`), no blink (`25`), no reverse (`27`), no hidden (`28`), no strikethrough (`29`).
  - Standard 8/16 foreground (`30–37`, `90–97`, default `39`) and background (`40–47`, `100–107`, default `49`) preserved as tagged ANSI indices so the host theme renders natively.
  - 256-color and 24-bit RGB via both semicolon (`38;5;n`, `38;2;r;g;b`, `48;5;n`, `48;2;r;g;b`) and ITU-T T.416 colon sub-parameter syntax (`38:2::r:g:b`, `48:2::r:g:b`, `38:5:n`, `48:5:n`).
- **Device Queries & Replies**:
  - **DA1 (`CSI c`)**: Replies `\x1b[?62;1;2;4;6;9;15;22c` (VT220 + ANSI color + SGR).
  - **DA2 (`CSI > c`)**: Replies `\x1b[>0;10;0c`.
  - **DSR (`CSI 5 n`)**: Replies `\x1b[0n` (terminal OK).
  - **CPR (`CSI 6 n` / `CSI ? 6 n`)**: Replies `\x1b[<row>;<col>R` or `\x1b[?<row>;<col>R` (1-based).
  - **XTVERSION (`CSI > 0 q`)**: Replies `\x1bP>|smux(0.1)\x1b\\`.
  - **DECSCUSR (`CSI Ps SP q`)**: Sets cursor shape and blink for `1..=6` (blinking/steady block, underline, bar).
  - **DECSTR (`CSI ! p`)**: Soft terminal reset (preserves cursor position per VT510).
  - **Kitty Keyboard Query (`CSI ? u` with 0 params)**: Replies `\x1b[?0u` (base mode; `=`, `>`, `<` flag mutations are accepted cleanly).
- **XTWINOPS (`CSI Ps t`)**: `18t` (grid cells), `14t` (grid pixels), `16t` (cell pixels) are answered from pane geometry. **`1t` (de-iconify) and `5t` (raise) are intentionally dropped**: on Wayland (`foot` + compositor) the protocol forbids client-side raise/focus-steal, so forwarding would be dead weight by policy, not omission (docs/62 §2.4).

### 2.3 DEC Private Modes, DECRQM, and XTSAVE/XTRESTORE
- **Tracked Modes (`CSI ? Ps h` / `CSI ? Ps l`)**:

| Mode | Name | Effect in `smux` |
| :--- | :--- | :--- |
| `1` | `DECCKM` | Application cursor keys (`CSI` vs `SS3` arrow translation on input) |
| `7` | `DECAWM` | Auto-wrap at right margin |
| `25` | `DECTCEM` | Cursor visibility |
| `47`, `1047`, `1049` | Alternate Screen | Saves/restores primary grid & cursor (`1049` clears alt buffer on entry) |
| `1000`, `1002`, `1003`, `1006` | Mouse Reporting | Enables mouse tracking & SGR coordinate forwarding |
| `1004` | Focus Reporting | Emits `\x1b[I` (focus in) and `\x1b[O` (focus out) on pane focus changes |
| `2004` | Bracketed Paste | Controls whether host pastes are wrapped in `\x1b[200~ ... \x1b[201~` |
| `2026` | Synchronized Output | Defers rendering while child frame update is in progress |
| `2031` | Color Theme Updates | Recognized in `DECRQM` |

- **DECRQM (`CSI ? Ps $ p`)**: Replies `\x1b[?Ps;1$y` (set), `\x1b[?Ps;2$y` (reset), or `\x1b[?Ps;0$y` (unrecognized). Used by Neovim 0.10+ to probe modes `2026`, `2004`, `1004`, etc.
- **XTSAVE / XTRESTORE (`CSI ? Ps s` / `CSI ? Ps u`)**: Saves and restores per-pane `dec_mode_value` state.
- **Standard Mode (`SM`/`RM` `CSI 4 h` / `CSI 4 l`)**: Toggles Insert Mode (`IRM`).

### 2.4 OSC Sequences (`\x1b] <num> ; <payload> (\x07 | \x1b\\)`)
- **OSC 0 / OSC 2**: Updates per-pane `grid.title`.
- **OSC 7 (`file://<host><path>`)**: Parses percent-encoded path into `grid.cwd` (used as priority 1 in `active_pane_cwd()` for new splits/tabs).
- **OSC 9 (dual-purpose)**: `9;4;<state>[;<progress>]` → ConEmu/Windows-Terminal progress state (`HostBridge.osc9_progress`, mirrored to host while the pane is active). `9;<text>` → iTerm2/Ghostty desktop notification → normalized to `HostEvent::Notification` (docs/62). Other numeric-prefixed forms (`9;<n>;…`, ConEmu taskbar family) are ignored, mirroring foot's own disambiguation.
- **OSC 10 (`?`) / OSC 11 (`?`)**: Replies with foreground (`rgb:ffff/ffff/ffff`) and active background color (`rgb:rrrr/gggg/bbbb`) so TUI apps (`neovim`, `bat`, etc.) detect dark/light background without blocking.
- **OSC 52 (`<target>;?`)**: Replies `\x1b]52;<target>;\x1b\\` for clipboard queries to prevent Neovim `:registers` stalls.
- **OSC 99 (Kitty desktop notifications)**: Params `i` (id), `d` (`d=0` = more stages pending), `p` (`title` default / `body` / `close`); single-slot accumulator per pane with id-mismatch discard (foot parity). Normalizes to `HostEvent::Notification` on the body/complete stage.
- **OSC 777 (`notify;<title>;<body>`)**: Desktop notification → `HostEvent::Notification`.
- **OSC 7501**: Structured program status protocol (see Section 4).
- **OSC 1337 (iTerm2 `StealFocus` / `RequestAttention`)**: Not parsed — macOS-only focus-steal semantics with no Linux/Wayland equivalent; intentional drop (docs/62 §2.4).

### 2.5 APC Sequences (`\x1b_ <payload> (\x07 | \x1b\\)`)
- **Kitty Graphics (`APC G ...`)**: Parsed and isolated cleanly in `apc_dispatch` without corrupting pane cells (`src/vte.rs`).
- **Sixel (`DCS ... q ... ST`)**: Captured, re-encoded, and forwarded at the emitting cursor position. Because the grid never models pixels, a per-pane `SixelState` overlay (docs/63) makes later cell writes over the covered rect force re-emission — that is how graphics get erased.

---

## 3. Host Terminal Integration Protocols (`smux` <-> Outer Emulator)

- **Host Window Title (OSC 2)**:
  - `Session::update_host_window_title` (`src/session.rs`) emits `\x1b]2;smux: <active_tab_title> (<tty>)\x07` (or `\x1b]2;smux (<tty>)\x07` when `tty` is non-empty and tab title is empty) at startup (`src/main.rs`), on tab switch/creation, and on tab rename (both IPC `rename-tab` and inline rename).
  - `TerminalGuard::drop` (`src/pty.rs`) emits `\x1b]2;\x07` on exit to clear the host title alongside disabling mouse tracking, bracketed paste, and alternate screen.
- **Wayland Clipboard (OSC 52)**:
  - `src/clipboard.rs` encodes mouse-drag and copy-mode selections as `\x1b]52;c;<base64>\x07` directly to the host terminal (e.g., `foot`), updating the Wayland clipboard without spawning `wl-copy`.
- **Bracketed Paste Framing (DEC 2004)**:
  - `smux` enables DEC 2004 on the host terminal and tracks chunked `\x1b[200~` / `\x1b[201~` watermarks across reads (`src/session.rs`), forwarding framed paste only when the active child pane has enabled mode 2004 (and stripping framing otherwise).
- **Mouse SGR 1006**:
  - `src/mouse.rs` parses host SGR mouse events (`CSI < btn ; col ; row M/m`) for tab-bar clicks, pane focus, border drag-resizing, wheel scrolling, and selection, or forwards pane-relative SGR events to child apps with `mouse_reporting` enabled.
- **Attention Delivery (docs/62)**:
  - The Session render drain splits **presentational** host events (Sixel, pointer shape, Kitty APC — visible pane only, stale hidden-pane events dropped) from **attention** events, which fire from ANY pane every frame.
  - `HostEvent::Notification` (from OSC 9 text / 777 / 99) is re-emitted to the host as `OSC 777;notify;<title>;<body>\x07`, with `title` prefixed by the pane attribution `tab <N> · <pane OSC 2 title | child process name>` — context the outer emulator cannot know — and control/`;` sanitization so app text cannot break out of the sequence.
  - BEL routes by focus: watched pane → raw `\x07` forwarded (host `bell.urgent`/beep policy applies); just-visited pane → latch consumed silently; background pane → latch retained.
  - Tab-bar badges are **derived per frame, never stored**: `●` bell (score 6) outranks OSC 7501 `⚠` blocked (5) / `✗` error (4) / `✓` done (3) / `⏳` working (2); the watched pane never badges its own tab. Badge diffs set `tab_bar_dirty` so the existing latch still skips unchanged frames.

---

## 4. Structured Program Status Protocol (`OSC 7501`)

Implemented in `src/osc_7501.rs` and dispatched by `VteDispatcher::osc_dispatch`:

- **Feature Query (`\x1b]7501;?\x07`)**: Parsed into `Osc7501Command::FeatureQuery`.
- **Clear (`\x1b]7501;clear[;id=<sub_id>]\x07`)**: Clears either the pane's entire `PaneRecordStore` (no `id`) or a specific sub-record (`id=...`).
- **Report (`\x1b]7501;report;...\x07`)**: Key-value pairs separated by `;` (with backslash unescaping for `\;`, `\=`, `\\`, `\n`) populating `ProgramRecord`:
  - `state`: `idle`, `working` (optional `progress=0..=100`), `done`, `blocked` (optional `kind=permission|question|auth`, `progress`), `error`
  - `id`: optional sub-record identifier (empty = root record)
  - `app`: application name (e.g. `terraform`, `cargo`)
  - `title`: short status title
  - `msg`: detailed message (used in `choose-tree` and IPC `focus` process fallback)

---

## 5. Complete OSC Protocol Reference (Standard & Modern Extensions)

General framing: `ESC ] <Ps> ; <Pt> ST` where `ESC ]` = `\x1b]` (`0x1B 0x5D`) and `ST` = `\x1b\\` (`0x1B 0x5C`, preferred) or `\x07` (`BEL`, `0x07`).

| OSC | Name | Wire Format & Parameters | `smux` Status |
| :--- | :--- | :--- | :--- |
| **`0`** | Icon Name + Window Title | `\x1b]0;<title>\x1b\\` | **Supported** (sets pane `grid.title`; `smux` also emits `OSC 2` to host) |
| **`1`** | Icon Name | `\x1b]1;<name>\x1b\\` | Ignored |
| **`2`** | Window Title | `\x1b]2;<title>\x1b\\` | **Supported** (sets pane `grid.title`; `smux` emits host title `\x1b]2;smux...\x07`) |
| **`4` / `104`** | Palette Color Set/Query/Reset | `\x1b]4;<idx>;<spec\|?>\x1b\\` / `\x1b]104[;<idx>]\x1b\\` | Not implemented |
| **`7`** | Current Working Directory | `\x1b]7;file://<host><percent-encoded-path>\x1b\\` | **Supported** (updates `grid.cwd` for `active_pane_cwd()`) |
| **`8`** | Hyperlinks | Open: `\x1b]8;<params>;<uri>\x1b\\` (`params` = colon-separated `id=...`)<br>Close: `\x1b]8;;\x1b\\` | Planned (Batch A) |
| **`9`** | iTerm2 Notification | `\x1b]9;<message>\x1b\\` | Not implemented |
| **`9;4`** | ConEmu / WT Progress Bar | `\x1b]9;4;<state>;<progress>\x1b\\`<br>`state`: `0`=hide, `1`=normal, `2`=error, `3`=indeterminate, `4`=warning; `progress`: `0..=100` | Planned (Batch A) |
| **`10` / `110`** | Default Foreground Color | `\x1b]10;?\x1b\\` → `\x1b]10;rgb:rrrr/gggg/bbbb\x1b\\`; `110` resets | **Supported** (`?` query replies `rgb:ffff/ffff/ffff`) |
| **`11` / `111`** | Default Background Color | `\x1b]11;?\x1b\\` → `\x1b]11;rgb:rrrr/gggg/bbbb\x1b\\`; `111` resets | **Supported** (`?` query replies active `pen.bg` RGB or `0000/0000/0000`) |
| **`12` / `112`** | Cursor Color | `\x1b]12;<spec\|?>\x1b\\`; `112` resets | Not implemented |
| **`22`** | Mouse Pointer Shape | `\x1b]22;<cursor-name>\x1b\\` | Not implemented |
| **`52`** | Clipboard Set / Query | Set: `\x1b]52;<sel>;<base64>\x1b\\`<br>Query: `\x1b]52;<sel>;?\x1b\\` (`sel` = `c`, `p`, `s`, `0..7`) | **Supported** (queries return `\x1b]52;<sel>;\x1b\\`; `smux` emits `OSC 52` to host on copy) |
| **`133`** | Semantic Prompts (FinalTerm) | `A` = prompt start, `B` = command/input start, `C` = output start, `D[;<code>]` = command end + exit status, `L` = fresh line | Planned (Batch A) |
| **`777`** | Desktop Notification (`urxvt`) | `\x1b]777;notify;<title>;<message>\x1b\\` | Planned (Batch A) |
| **`7501`** | Structured Program Status | `\x1b]7501;?\x07`, `clear[;id=...]`, `report;state=...;app=...;title=...;msg=...` | **Supported** (`src/osc_7501.rs`) |
