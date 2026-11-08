# Rio Glyph Protocol & Multiplexer Integration Specification

This document provides an in-depth analysis of Raphael Amorim's **Glyph Protocol** (2026), its reference implementation in **Rio Terminal** (`rio/rio-vt/src/ansi/glyph_protocol.rs`), client-side examples in **`glyph-protocol-examples/`**, and the exact architectural requirements for integrating the protocol into our ultra-efficient Linux terminal multiplexer in Rust.

It also documents the resource monitoring workflow using `~/.config/fish/functions/systemd-usage.fish`.

---

## 1. What is the Rio Glyph Protocol?

Traditionally, terminal applications (such as Neovim plugins, status bars, and modern CLIs) rely on **out-of-band patched fonts** (e.g. Nerd Fonts, Powerline, Font Awesome) to display icons. This workflow has major flaws:
- **Distribution Overhead**: Users must download 20–50 MB patched font files containing thousands of glyphs they never use.
- **Ecosystem Coupling**: Adding a new icon requires the entire font repository and all downstream font patchers to release updates.
- **Invisible Degradation**: An application cannot programmatically check if the host terminal has a specific icon installed; it simply writes the codepoint and hopes it does not render as a replacement box ("tofu" ``).

### The Solution:
The **Glyph Protocol** allows CLI and TUI applications to ship **custom vector glyph outlines directly over the terminal escape stream at runtime**, without requiring patched fonts. Registrations are strictly constrained to Unicode Private Use Areas (PUA), ensuring that regular text characters (`a`, `ssh`, URLs) can never be spoofed or overridden.

```
┌─────────────────────────────────────────────────────────────────────────────┐
│ Application (e.g. ratatui, Neovim, bubbletea)                               │
└──────────────────────────────────────┬──────────────────────────────────────┘
                                       │ 1. Probe: ESC _ 25a1 ; s ESC \
                                       ▼
┌─────────────────────────────────────────────────────────────────────────────┐
│ Terminal Emulator / Multiplexer                                             │
│ - Advertises: ESC _ 25a1 ; s ; fmt=glyf,colrv0,colrv1 ESC \                 │
└──────────────────────────────────────┬──────────────────────────────────────┘
                                       │ 2. Register: ESC _ 25a1 ; r ; cp=100000 ; <base64 glyf> ESC \
                                       ▼
┌─────────────────────────────────────────────────────────────────────────────┐
│ Terminal Glossary: Maps U+100000 -> Vector Outline Cache                    │
│ - When U+100000 is printed, rasterizes vector glyph at exact cell font size │
└─────────────────────────────────────────────────────────────────────────────┘
```

---

## 2. Protocol Wire Specification & Framing

### 2.1 Transport: APC Sequences
The protocol uses **APC (Application Program Command)**:
$$\text{ESC \_ } \dots \text{ ESC } \backslash \quad (\texttt{\textbackslash x1b\_} \dots \texttt{\textbackslash x1b\textbackslash\textbackslash})$$
Every message begins with the fixed prefix **`25a1`** (Unicode `U+25A1` WHITE SQUARE in hex). Terminals that do not implement the protocol immediately drop any APC body not starting with `25a1`.

### 2.2 Wire Framing:
```
ESC _ 25a1 ; <verb> [ ; key=value ]* [ ; <base64-payload> ] ESC \
```

### 2.3 The Four Verbs:
| Verb | Name | Description |
| :--- | :--- | :--- |
| **`s`** | **Support** | Negotiates supported formats (`fmt=glyf,colrv0,colrv1`). Doubles as a detection ping (a reply confirms support; timeout confirms lack of support). |
| **`q`** | **Query** | Queries the coverage of a codepoint (`status=system`, `status=glossary`, `status=system,glossary`, or empty). |
| **`r`** | **Register** | Registers a vector glyph at a specified PUA codepoint. |
| **`c`** | **Clear** | Clears a single PUA slot (`cp=<hex>`) or clears the entire session glossary. |

### 2.4 Payload Formats:
1. **`fmt=glyf` (Monochrome)**: OpenType `glyf` simple-glyph record. Outlines are rendered dynamically in the cell's current foreground color.
2. **`fmt=colrv0` (Flat Layered Color)**: Up to 16 flat-color layers with OpenType `COLR` v0 + `CPAL` palettes.
3. **`fmt=colrv1` (Vector Paint Graph)**: OpenType `COLR` v1 paint graph supporting linear gradients, radial gradients, transforms, and composites.

### 2.5 Allowed PUA Namespace:
Registrations are strictly confined to the three Unicode Private Use Areas:
- **Basic PUA**: `U+E000` – `U+F8FF` (Plane 0)
- **Supplementary PUA-A**: `U+F0000` – `U+FFFFD` (Plane 15)
- **Supplementary PUA-B**: `U+100000` – `U+10FFFD` (Plane 16)
Any attempt to register codepoints outside these ranges is rejected with `reason=out_of_namespace`.

---

## 3. Multiplexer Architectural Challenges

Integrating the Glyph Protocol into a terminal multiplexer introduces three critical engineering challenges:

### Challenge 1: Cross-Pane Session Scoping & Codepoint Collisions
Section 4 of the specification dictates:
> *"Each terminal session (tab, pane, PTY) owns its own glossary. Two sessions can independently register `U+E0A0`, each pointing at a different glyph. Registrations MUST NOT leak between sessions."*

In a multiplexer with multiple split panes:
- **Pane 1** (Neovim) registers `U+100000` as a Git branch icon.
- **Pane 2** (Docker CLI) registers `U+100000` as a container whale icon.
If the multiplexer forwarded raw APC sequences to the host terminal, Pane 2 would overwrite Pane 1's registration in the host terminal!

### Challenge 2: Host Terminal Support & Graceful Degradation
- If the host terminal is **Rio**, the host can render `glyf`, `colrv0`, and `colrv1`.
- If the host terminal is **Foot**, **Alacritty**, or **Kitty**, the host terminal does not implement Glyph Protocol.
The multiplexer must handle feature negotiation transparently so client applications know whether they can emit glyphs.

### Challenge 3: Wide Glyphs (`width=2`) and Split Borders
The protocol allows registering wide glyphs (`width=2`):
- The logical `wcwidth` remains `1` so cursor arithmetic and line wrapping stay in sync.
- The visual glyph paints across 2 visual cells in pixels (the application emits a trailing space).
- **The Split Boundary Risk**: If an application outputs a `width=2` glyph at the rightmost edge of a pane (e.g. column 79 before a vertical split border at column 80), the rasterized glyph will bleed across the border into the adjacent pane unless properly guarded!

---

## 4. Multiplexer Architectural Design in Rust

```
┌─────────────────────────────────────────────────────────────────────────────┐
│ Pane 1 (Neovim)                              Pane 2 (Docker CLI)            │
│ Local Reg: U+100000 -> Git Branch            Local Reg: U+100000 -> Whale   │
└──────────────────────┬──────────────────────────────────────┬───────────────┘
                       │ APC Register                         │ APC Register
                       ▼                                      ▼
┌─────────────────────────────────────────────────────────────────────────────┐
│                    Multiplexer Virtualization Engine                        │
│                                                                             │
│  Pane 1 Local U+100000  ──► Remapped to Host ──► U+100001 (Unique Host Slot)│
│  Pane 2 Local U+100000  ──► Remapped to Host ──► U+100002 (Unique Host Slot)│
│                                                                             │
│  - Per-Pane Glossary Table: HashMap<u32, u32> (local_cp -> host_cp)         │
│  - Host PUA-B Slot Allocator: Free-list in U+100000..U+10FFFD               │
└──────────────────────────────────────┬──────────────────────────────────────┘
                                       │ Differential Render (Translate cp)
                                       ▼
┌─────────────────────────────────────────────────────────────────────────────┐
│ Host Terminal (Rio)                                                         │
│ - Host Glossary receives unique registrations for U+100001 and U+100002     │
│ - Zero collision between splits!                                            │
└─────────────────────────────────────────────────────────────────────────────┘
```

### 4.1 Data Structures in Rust

```rust
use std::collections::HashMap;

pub const HOST_PUA_START: u32 = 0x10_0000;
pub const HOST_PUA_END: u32 = 0x10_FFFD;

pub struct PaneGlossary {
    /// Maps pane local PUA codepoints to host-allocated PUA codepoints.
    pub local_to_host: HashMap<u32, u32>,
    /// Reverse mapping for queries.
    pub host_to_local: HashMap<u32, u32>,
}

pub struct GlobalGlossaryAllocator {
    pub next_slot: u32,
    pub free_list: Vec<u32>,
}

impl GlobalGlossaryAllocator {
    pub fn new() -> Self {
        Self {
            next_slot: HOST_PUA_START,
            free_list: Vec::with_capacity(1024),
        }
    }

    pub fn allocate(&mut self) -> Option<u32> {
        if let Some(reused) = self.free_list.pop() {
            return Some(reused);
        }
        if self.next_slot <= HOST_PUA_END {
            let slot = self.next_slot;
            self.next_slot += 1;
            Some(slot)
        } else {
            None // Glossary space exhausted
        }
    }

    pub fn free(&mut self, slot: u32) {
        if slot >= HOST_PUA_START && slot <= HOST_PUA_END {
            self.free_list.push(slot);
        }
    }
}
```

### 4.2 Interception & Translation in the Main Event Loop

1. **PTY Ingestion Phase (APC Interception)**:
   - When an APC sequence `\x1b_25a1;...` is parsed from a pane's PTY:
     - If verb is **`s` (Support)**: The multiplexer immediately responds to the pane with the cached host terminal capability:
       `\x1b_25a1;s;fmt=glyf,colrv0,colrv1\x1b\`.
     - If verb is **`r` (Register)**:
       1. Allocate a unique `host_cp` from `GlobalGlossaryAllocator`.
       2. Map `pane.glossary.local_to_host.insert(local_cp, host_cp)`.
       3. Rewrite the APC sequence header replacing `cp={:x}` with `cp={:x}` (`host_cp`).
       4. Forward the rewritten registration directly to the host terminal.
     - If verb is **`c` (Clear)**:
       1. Free the allocated `host_cp` slots.
       2. Forward clear sequence for the corresponding `host_cp` to host terminal.
2. **Screen Diffing & Serialization Phase**:
   - In Stage 6 (ANSI serialization), when writing out cell codepoints for Pane $P$:
     ```rust
     let codepoint_to_emit = if glyph_protocol::is_pua(cell.codepoint) {
         pane.glossary.local_to_host.get(&cell.codepoint).copied().unwrap_or(cell.codepoint)
     } else {
         cell.codepoint
     };
     ```
   - Regular text is untouched. PUA glyphs are seamlessly mapped to their collision-free host slots.
3. **Split Border Guarding (`width=2`)**:
   - If a cell has `width == 2` and its position is `col == pane.width - 1` (immediately adjacent to a vertical border):
     - Replace the cell with an empty spacer to ensure the vector glyph does not bleed across the border column into the adjacent pane.

---

## 5. CPU and Memory Monitoring via `systemd-usage.fish`

The developer workspace contains a specialized fish utility at `~/.config/fish/functions/systemd-usage.fish`.

### 5.1 How `systemd-usage` Works
Rather than relying on inaccurate `/proc/stat` polling, `systemd-usage.fish` inspects the Linux **cgroup v2** hierarchy directly under `/sys/fs/cgroup/user.slice/...`:
- **CPU Accounting**: Reads `cpu.stat` (`usage_usec`, `nr_periods`, `nr_throttled`, `throttled_usec`).
- **Memory Tracking**: Reads `memory.current`, `memory.peak`, and `memory.max`.
- **Process Inspection**: Reads `cgroup.procs` and samples per-process CPU usage via `top -b`.

### 5.2 Command Reference
```fish
systemd-usage [cmd] [unit] [N] [logfile.csv]
```
- `cmd`:
  - `report` (default): Prints an instant one-shot summary of CPU quota, cpuset, 2-second sampled CPU cores, throttling, memory current/peak, and top 10 processes.
  - `watch [N] [logfile.csv]`: Continuous live monitoring every `N` seconds (default 3s). Optionally appends structured historical samples to a CSV file.
  - `status`: Displays `systemctl --user status`.
  - `log`: Streams live journal logs via `journalctl --user -u <unit> -f`.
  - `stop`: Gracefully terminates the systemd unit.

### 5.3 Benchmarking the Multiplexer Under `systemd-usage`

To benchmark the multiplexer or test workloads under strict cgroup measurement:

#### Step 1: Launch via `systemd-run --user`
```bash
systemd-run --user --unit=mux-bench --service-type=exec \
    playground/bench-all/target/release/bench-all
```

#### Step 2: Live Monitor in Fish
```fish
systemd-usage mux-bench.service
```

#### Step 3: Stream Historical Metrics to CSV
```fish
systemd-usage watch 1 mux-bench.service mux_metrics.csv
```

#### Sample Empirical Output Recorded on System:
```
== mux-bench.service ==
 limits:
   cpu quota : unlimited
   cpuset    : 0-19   (restricted to these CPUs)
   memory    : 1.3MiB / unlimited

 live CPU (2 s sample):
   cores     : 0.54

 throttle (since unit start):
   windows at ceiling : 0 / 0 (0%)
   time forced-idle   : 0s

 processes (instant %CPU, top 10):
19577 99.9 bench-all
```

### 5.4 Key Takeaways
1. **True Cgroup Accuracy**: By reading `/sys/fs/cgroup`, `systemd-usage` accounts for all child PTY shells, worker threads, and memory allocations with zero kernel estimation drift.
2. **Instant Memory Verification**: Confirming that our lazy demand-paged multiplexer stays under 15–25 MB under multi-pane contention.
3. **Throttling Detection**: Alerts us immediately if CPU quota limits (`cpu.max`) throttle the render event loop.
