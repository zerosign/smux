# Document 55: Comprehensive Mathematical, Layout, and Memory Calculations

> **Focus**: An exhaustive technical taxonomy and mathematical reference of all calculations, geometric formulas, memory alignments, spatial metrics, and bit-manipulations executed across the `smux` terminal multiplexer.

---

## 1. Architectural Overview & Calculation Taxonomy

Because `smux` is single-process, clientless, and operates directly over raw Linux PTY descriptors without external widget toolkits, every visual cell, memory address, and timing interval is derived deterministically from first principles.

All calculations in `smux` are classified into **10 core computational domains**:

```
                              smux Calculation Domains
                                          │
    ┌─────────────────┬───────────────────┼───────────────────┬─────────────────┐
    ▼                 ▼                   ▼                   ▼                 ▼
[1. Memory &      [2. BSP Layout      [3. Spatial         [4. VTE Grid        [5. Bitmask
 Alignment Math]   Geometry Engine]    Manhattan Metric]   Addressing Math]    Damage Tracking]
    │                 │                   │                   │                 │
    ▼                 ▼                   ▼                   ▼                 ▼
[6. SWAR Bit-     [7. Kinetic Motion  [8. Coordinate      [9. Zero-Alloc      [10. Centered UI
 Twiddling Ops]    Pacing Physics]     Normalization]      Fast Serializer]    Modal Clamping]
```

---

## 2. Mathematical Domain Classifications

### Domain 1: Memory & Cache-Line Alignment Arithmetic (`src/ring.rs`, `src/cell.rs`)
Ensures data structures fit hardware L1 cache lines and virtual memory page boundaries.

1. **64-Byte L1 Cache Line Padding**:
   $$\text{line\_bytes} = (\text{cols} \times \operatorname{sizeof}(\text{Cell}) + 63) \mathbin{\&} \sim 63$$
   *File*: `src/ring.rs:29`  
   *Purpose*: Aligns each row in the virtual circular ring buffer to a 64-byte boundary. Prevents two adjacent rows from sharing an L1 cache line, eliminating false sharing and unaligned SIMD loads.

2. **4 KB Virtual Memory Page-Boundary Rounding**:
   $$\text{total\_bytes} = (\text{raw\_total} + \text{page\_size} - 1) \mathbin{\&} \sim(\text{page\_size} - 1)$$
   *File*: `src/ring.rs:31`  
   *Purpose*: Aligns the buffer size to an exact multiple of the Linux kernel memory page size ($4096\text{ bytes}$) for anonymous `memfd_create` and double-mapped virtual `mmap`.

3. **Virtual Mirror Ring Wrapping**:
   $$\text{index} = \text{logical\_line} \pmod{\text{capacity\_lines}}$$
   *File*: `src/ring.rs:113`  
   *Purpose*: Translates logical historical line numbers into physical slice pointers in $O(1)$. Combined with double virtual address mapping, history reads wrap contiguously without branching.

---

### Domain 2: Binary Space Partitioning (BSP) Geometric Layout Engine (`src/bsp.rs`)
Calculates the spatial division of screen real estate across arbitrary nested panes.

1. **Divider Line Reservation & Available Budget**:
   $$\text{available} = \text{bounds} - 1 \quad (\text{1 column or row reserved for divider})$$
   *File*: `src/bsp.rs:174, 186, 417, 426`  
   *Purpose*: Reserves exactly 1 cell along the split axis for the border divider.

2. **First Child Dimension with Positive Floor**:
   $$\text{dim}_1 = \max(1, \operatorname{round}(\text{available} \times \text{ratio}))$$
   *File*: `src/bsp.rs:178, 190, 418, 427`  
   *Purpose*: Uses floating-point rounding to allocate cells proportional to the split ratio while enforcing a hard minimum of 1 cell to prevent 0-width panes.

3. **Second Child Dimension (Conservation of Space)**:
   $$\text{dim}_2 = \operatorname{saturating\_sub}(\text{available}, \text{dim}_1)$$
   *File*: `src/bsp.rs:179, 191, 419, 428`  
   *Purpose*: Enforces the invariant $\text{dim}_1 + 1 + \text{dim}_2 \equiv \text{parent bounds}$, guaranteeing that pixel rounding errors never accumulate across nested subtrees.

4. **Recursive Sub-Rectangle Spatial Offsets**:
   - **Horizontal Split (Top / Bottom)**:
     $$\text{Rect}_1 = (X, Y, W, \text{dim}_1)$$
     $$\text{Rect}_2 = (X, Y + \text{dim}_1 + 1, W, \text{dim}_2)$$
   - **Vertical Split (Left / Right)**:
     $$\text{Rect}_1 = (X, Y, \text{dim}_1, H)$$
     $$\text{Rect}_2 = (X + \text{dim}_1 + 1, Y, \text{dim}_2, H)$$
   *File*: `src/bsp.rs:181-195, 420-433`

5. **Normalized Ratio Delta Calculation for Resizing**:
   $$\Delta_{\text{ratio}} = \frac{\Delta_{\text{cells}}}{\text{available\_cells}}$$
   $$\text{new\_ratio} = \begin{cases} \text{ratio} + \Delta_{\text{ratio}} & \text{for Right / Down} \\ \text{ratio} - \Delta_{\text{ratio}} & \text{for Left / Up} \end{cases}$$
   *File*: `src/bsp.rs:478-483`  
   *Purpose*: Converts integer character cell resize deltas into normalized floating-point ratio shifts.

6. **Ratio Safety Clamping**:
   $$\text{ratio} \leftarrow \operatorname{clamp}(\text{new\_ratio}, 0.05, 0.95)$$
   *File*: `src/bsp.rs:339`  
   *Purpose*: Prevents panes from being resized off-screen or squashed out of existence.

7. **Minimum Resize Threshold**:
   $$\text{available} \ge 2 \times \text{min\_cells} \quad (\text{min\_cells} = 4\text{ cols or } 2\text{ rows})$$
   *File*: `src/bsp.rs:470-475`  
   *Purpose*: Rejects resize requests when panes are already at minimum usable size.

---

### Domain 3: Spatial Navigation & Directional Manhattan Metric (`src/session.rs`)
Determines which pane receives focus when pressing `Ctrl+B Arrows` or `Ctrl+B h/j/k/l`.

* **Directional Edge Distance Penalty**:
  $$\text{Cost} = 100{,}000 + (\text{primary\_edge\_dist} \times 10) + (\text{cross\_axis\_gap} \times 100)$$
  *File*: `src/session.rs:800-815`  
  *Purpose*: Calculates an asymmetric weighted Manhattan distance between the active pane and candidate panes:
  - `primary_edge_dist`: Distance along the movement axis.
  - `cross_axis_gap`: Distance between parallel edges on the perpendicular axis. Non-overlapping panes are heavily penalized ($100\times$), ensuring intuitive geometric focus transitions.

---

### Domain 4: VTE Terminal State Machine & 2D Grid Addressing (`src/vte_handler.rs`, `src/cursor.rs`)
Translates escape sequences into linear memory offsets.

1. **1-Based to 0-Based Coordinate Clamping**:
   $$\text{row}_0 = \min(\operatorname{saturating\_sub}(\text{param}_{\text{row}}, 1), \text{height} - 1)$$
   $$\text{col}_0 = \min(\operatorname{saturating\_sub}(\text{param}_{\text{col}}, 1), \text{width} - 1)$$
   *File*: `src/vte_handler.rs:929-934`  
   *Purpose*: Translates ANSI 1-based escape parameters (`\x1b[row;colH`) into zero-indexed memory offsets clamped within the pane boundary.

2. **Circular Grid Row Pointer Shift (Zero-Memmove Scrolling)**:
   $$\text{row\_offset} = (\text{row\_offset} + n) \pmod{\text{height}}$$
   *File*: `src/vte_handler.rs:374`  
   *Purpose*: Implements hardware-like display scrolling: shifts the visible top row pointer in $O(1)$ without copying memory lines.

3. **2D Grid Linear Memory Indexing**:
   $$\text{linear\_index} = \left((\text{row\_offset} + \text{cursor\_row}) \pmod{\text{height}}\right) \times \text{width} + \text{cursor\_col}$$
   *File*: `src/vte_handler.rs:248-251`

---

### Domain 5: Bitmask Arithmetic & Damage Tracking (`src/damage.rs`, `src/simd.rs`)
Tracks screen changes at zero allocation cost so smux only redraws modified cells.

1. **64-Bit Word Index and Bitmask Shift**:
   $$\text{word\_idx} = \left\lfloor \frac{\text{row}}{64} \right\rfloor, \quad \text{bit\_mask} = 1\text{ULL} \ll (\text{row} \pmod{64})$$
   $$\text{words}[\text{word\_idx}] \mathbin{\vert=} \text{bit\_mask}$$
   *File*: `src/damage.rs:37-41`  
   *Purpose*: Packs up to 64 rows of screen damage into a single `u64` bitfield.

2. **Hardware Count Trailing Zeros ($O(1)$ Row Scanning)**:
   $$\text{row} = \text{word\_idx} \times 64 + \operatorname{CTZ}(\text{word})$$
   $$\text{word} \mathbin{\&=} (\text{word} - 1) \quad (\text{clears lowest set bit})$$
   *File*: `src/damage.rs:88-100`  
   *Purpose*: Uses CPU instruction `tzcnt` / `bsf` to iterate only over damaged rows in single-digit clock cycles.

---

### Domain 6: 64-Bit Bit-Twiddling SWAR Parser Math (`src/parser/scan.rs`, `src/parser/params.rs`)
Scans ASCII streams 8 bytes at a time in a single 64-bit CPU register.

1. **SWAR (SIMD Within A Register) Printable ASCII Detection**:
   $$\text{has\_control} = \left((V - 0x2020202020202020) \mathbin{\vert} (0x7F7F7F7F7F7F7F7F - V)\right) \mathbin{\&} 0x8080808080808080$$
   *File*: `src/parser/scan.rs:27`  
   *Purpose*: Checks 8 bytes simultaneously in one CPU register for non-printable characters (`< 0x20` or `== 0x7F`).

2. **Branchless Decimal Accumulation**:
   $$\text{val} = \min(\text{val} \times 10 + \text{digit}, 65535)$$
   *File*: `src/parser/params.rs:35`

---

### Domain 7: Kinetic Motion & Adaptive Pacing Physics (`src/render_policy.rs`)
Reconciles sub-millisecond typing latency (< 200 µs) with 200+ MB/s bulk logging throughput.

1. **Interactive Kinetic Impulse**:
   $$E_{\text{now}} \leftarrow 1000 \quad (\text{on human keystroke } n \le 16\text{ bytes outside paste})$$
   *File*: `src/render_policy.rs:56-60`

2. **Kinetic Drag of PTY Bytes**:
   $$\Delta E_{\text{drag}} = \left\lfloor \frac{n_{\text{bytes}}}{4} \right\rfloor, \quad E \leftarrow \max(0, E - \Delta E_{\text{drag}})$$
   *File*: `src/render_policy.rs:69-73`  
   *Purpose*: Neovim keystroke echoes (40B) and LSP autocomplete popups (1,600B) leave $E > 300$, rendering immediately. Bulk build floods (4,096+B) drain $E \to 0$, engaging the 125 Hz debounce batcher.

3. **Continuous Exponential Time Decay**:
   $$\Delta E_{\text{decay}} = \left\lfloor \frac{\Delta t_{\mu s}}{250} \right\rfloor, \quad E \leftarrow \max(0, E - \Delta E_{\text{decay}})$$
   *File*: `src/render_policy.rs:81-84`  
   *Purpose*: Bleeds off interactive energy with a half-life of $\approx 25\text{ ms}$, ensuring idle states return to 125 Hz batching.

---

### Domain 8: Selection, Copy-Mode, & Coordinate Normalization (`src/copy_mode.rs`, `src/session.rs`)
Translates mouse drags into historical text selections.

1. **Absolute Buffer Line Calculation**:
   $$\text{abs\_line} = \text{head} + \text{viewport\_row} - \text{scroll\_offset}$$
   *File*: `src/session.rs:188-195`

2. **Spatial Ordering Normalization**:
   $$(p_1, p_2) = \begin{cases} (\text{anchor}, \text{target}) & \text{if } \text{anchor} \le \text{target} \\ (\text{target}, \text{anchor}) & \text{if } \text{target} < \text{anchor} \end{cases}$$
   *File*: `src/session.rs:1780-1795`  
   *Purpose*: Ensures text selection logic functions identically whether dragging forwards or backwards.

3. **SGR 1006 1-Based to 0-Based Translation**:
   $$\text{col}_0 = \text{event.col} - 1, \quad \text{row}_0 = \text{event.row} - 1$$
   *File*: `src/session.rs:1145`

---

### Domain 9: Zero-Allocation Fast Serialization (`src/sink.rs`)
Emits escape codes to stdout without heap formatting (`format!`).

* **Branchless Integer-to-ASCII Base-10 Decomposition**:
  $$\text{digit}_4 = \left\lfloor \frac{n}{10000} \right\rfloor, \quad n \leftarrow n \pmod{10000}$$
  $$\text{digit}_3 = \left\lfloor \frac{n}{1000} \right\rfloor, \quad n \leftarrow n \pmod{1000}$$
  $$\text{digit}_2 = \left\lfloor \frac{n}{100} \right\rfloor, \quad n \leftarrow n \pmod{100}$$
  $$\text{digit}_1 = \left\lfloor \frac{n}{10} \right\rfloor, \quad \text{digit}_0 = n \pmod{10}$$
  *File*: `src/sink.rs:182-225`  
  *Purpose*: Serializes integer coordinates directly into output byte slices without runtime allocations.

---

### Domain 10: Centered UI Modals & TabBar Layout (`src/tabbar.rs`, `src/choose_tree.rs`)
Calculates centered dialog positions, status bars, and overflow scrolling windows.

1. **Modal Dialog Centering**:
   $$\text{box\_x} = \left\lfloor \frac{\text{screen\_cols} - \text{box\_w}}{2} \right\rfloor, \quad \text{box\_y} = \left\lfloor \frac{\text{screen\_rows} - \text{box\_h}}{2} \right\rfloor$$
   *File*: `src/choose_tree.rs:140-141`

2. **Modal Viewport Scroll Clamping**:
   $$\text{scroll\_offset} \leftarrow \min(\text{scroll\_offset}, \text{selected\_idx})$$
   $$\text{scroll\_offset} \leftarrow \max(\text{scroll\_offset}, \text{selected\_idx} - \text{content\_h} + 1)$$
   *File*: `src/choose_tree.rs:149-154`

3. **TabBar Centering & Overflow Math**:
   $$\text{total\_spacing} = 2 \times (\text{num\_tabs} - 1)$$
   $$\text{total\_text\_len} = \sum \text{item\_len} + \text{total\_spacing}$$
   $$\text{start\_col} = \begin{cases} \left\lfloor \frac{\text{screen\_cols} - \text{total\_text\_len}}{2} \right\rfloor & \text{if } \text{screen\_cols} > \text{total\_text\_len} \\ 2 & \text{otherwise} \end{cases}$$
   *File*: `src/tabbar.rs:77-84`
