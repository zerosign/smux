# Document 56: Comprehensive Algorithms and Data Structures Reference

> **Focus**: An exhaustive technical guide to all fundamental data structures, memory layouts, state machines, and algorithms implemented in `smux`, including time/space complexity analysis and invariants.

---

## 1. Data Structures Architecture

```
                               smux Core Data Structures
                                          │
    ┌─────────────────┬───────────────────┼───────────────────┬─────────────────┐
    ▼                 ▼                   ▼                   ▼                 ▼
[TerminalCell]   [Virtual Ring Buffer] [BspArena & Tree]   [DamageTracker]    [RenderGovernor]
 (16-byte packed   (Double-mapped        (Flat-array arena   (Zero-alloc        (Kinetic momentum
  cache aligned)    memfd circular)       $O(1)$ allocator)   64-bit bitmasks)   leaky integrator)
```

---

### 1.1. `TerminalCell`: 16-Byte Cache-Aligned Cell (`src/cell.rs`)
The fundamental visual atom of the terminal. Every character displayed in `smux` is stored as an instance of this struct.

```rust
#[repr(C, align(16))]
pub struct TerminalCell {
    pub codepoint: u32,
    pub fg_color: u32,
    pub bg_color: u32,
    pub attr: u16,
    pub width: u8,
    pub flags: u8,
}
```

* **Memory Layout & Hardware Alignment**:
  - `#[repr(C, align(16))]`: Exactly 16 bytes per cell.
  - **L1 Cache Line Invariant**: A standard x86_64 CPU cache line is 64 bytes. Exactly **4 cells fit in a single L1 cache line** ($4 \times 16\text{ B} = 64\text{ B}$).
  - SIMD registers (128-bit SSE / 256-bit AVX2) can load 1 cell per 128-bit register or 2 cells per 256-bit register with zero unaligned penalty.
* **Tagged Color Word Architecture (`fg_color`, `bg_color`)**:
  Rather than an enum with runtime discriminant tag overhead, colors are packed into a single 32-bit unsigned integer using the highest byte as a tag:
  $$\text{Color Word} = \text{TAG} \mathbin{\vert} \text{Payload}$$
  - `TAG_DEFAULT = 0x00_00_00_00`: Uses host terminal default (`\x1b[39m` / `\x1b[49m`), preserving transparency.
  - `TAG_ANSI = 0x01_00_00_00`: Standard 16-color ANSI (`idx \in [0, 15]`), mapping directly to host theme palette.
  - `TAG_256 = 0x02_00_00_00`: Indexed 256-color palette (`idx \in [0, 255]`).
  - `TAG_RGB = 0x03_00_00_00`: 24-bit TrueColor packed as `(R << 16) | (G << 8) | B`.
* **Field Encodings**:
  - `attr: u16`: Bitflags (`1 = Bold`, `2 = Underline`, `4 = Reverse/Selected`, `8 = Italic`, `16 = Dim`, `32 = Strikethrough`).
  - `width: u8`: Cell column footprint (1 for normal ASCII, 2 for East Asian Wide/emojis, 0 for spacer continuation).
  - `flags: u8`: Bit 0 indicates `CELL_SPACER` (the dummy trailing cell that follows a 2-column wide character).

---

### 1.2. `Buffer`: Double-Mapped Virtual Circular Memory Ring (`src/ring.rs`)
Stores historical scrollback lines with infinite wrapping in $O(1)$ time without branching or memory shifts.

```rust
pub struct Buffer {
    cols: usize,
    line_bytes: usize,
    capacity_lines: usize,
    total_bytes: usize,
    head: usize,
    ptr: *mut u8,
}
```

* **Virtual Address Mirroring Technique**:
  - An anonymous file descriptor is allocated via `rustix::fs::memfd_create`.
  - The file is sized to $\text{total\_bytes} = \text{capacity\_lines} \times \text{line\_bytes}$, rounded to 4 KB pages.
  - `smux` reserves a contiguous virtual address range of $2 \times \text{total\_bytes}$ using an anonymous map, then maps the *same physical memfd twice* back-to-back:
    ```
    Virtual Memory Address Space:
    [ Page 0 .. Page N-1 ] [ Page 0 .. Page N-1 ]
    ├─────────────────────┼─────────────────────┤
    │ Physical Mapping 1  │ Physical Mapping 2  │
    └─────────────────────┴─────────────────────┘
    ```
* **The Zero-Branch Invariant**:
  When reading a historical window of $K$ lines starting at line $L$, the physical offset wraps naturally:
  $$\text{slice\_ptr} = \text{ptr} + (L \pmod{\text{capacity\_lines}}) \times \text{line\_bytes}$$
  Because the second mapping mirrors the first, any read that crosses the end boundary seamlessly spills into the mirror without checking bounds or copying chunks.

---

### 1.3. `BspArena`: Flat-Array Binary Space Partitioning Tree (`src/bsp.rs`)
The window splitting and layout engine for terminal panes.

```rust
pub type NodeId = usize;
pub const NULL_NODE: NodeId = usize::MAX;

pub struct BspArena {
    pub root: NodeId,
    pub nodes: Vec<BspNode>,
    pub free_list: Vec<NodeId>,
}

pub enum BspNode {
    Empty,
    Leaf {
        pane_id: u32,
        parent: NodeId,
        rect: Rect,
    },
    Split {
        axis: SplitAxis, // Horizontal or Vertical
        ratio: f32,      // 0.05 to 0.95
        parent: NodeId,
        left: NodeId,    // Top or Left child
        right: NodeId,   // Bottom or Right child
        rect: Rect,
    },
}
```

* **Flat-Array Arena Invariants**:
  - Pointers are replaced by integer indices (`NodeId`).
  - Allocation is $O(1)$: recycled from `free_list` or pushed to the vector.
  - Deallocation is $O(1)$: node is marked `Empty` and index is pushed to `free_list`.
  - Cache Locality: All nodes reside in contiguous heap memory.
* **Parent Pointer Symmetry**:
  Every non-root node maintains a strict pointer to its parent:
  $$\text{node.parent}() \ne \text{NULL\_NODE} \implies \text{parent.left} == \text{node} \lor \text{parent.right} == \text{node}$$

---

### 1.4. `DamageTracker`: Zero-Allocation Bitmask Damage Engine (`src/damage.rs`)
Tracks dirty screen rows to eliminate redundant redraws.

```rust
pub struct DamageTracker {
    words: [u64; 4], // Covers up to 256 rows
}
```

* **Bitfield Packing**:
  Row $R$ is tracked by bit $R \pmod{64}$ in word $\lfloor R / 64 \rfloor$.
* **Space Complexity**: Exactly 32 bytes of stack memory. Zero heap allocations.

---

### 1.5. `RenderGovernor`: Kinetic Motion Frame Pacer (`src/render_policy.rs`)
Dynamically reconciles typing latency (< 200 µs) with bulk throughput (200+ MB/s).

```rust
pub struct RenderGovernor {
    pub energy: u32, // 0 (bulk flood) to 1000 (interactive peak)
    pub last_render_time: Instant,
    pub last_update_time: Instant,
    pub fast_path_min_interval: Duration,  // 1 ms
    pub batch_debounce_interval: Duration, // 8 ms (125 Hz)
    pub energy_fast_path_threshold: u32,   // 300
    pub human_typing_threshold_bytes: usize, // 16 bytes
}
```

---

## 2. Algorithms & Computational Complexity

```
                                smux Core Algorithms
                                          │
    ┌─────────────────┬───────────────────┼───────────────────┬─────────────────┐
    ▼                 ▼                   ▼                   ▼                 ▼
[BSP Partitioning & [Differential SIMD   [Hardware CTZ       [SWAR 64-bit       [Adaptive Kinetic
 Tree Pruning]       Row Diffing]        Damage Scanning]     ASCII Scanner]     Pacing Engine]
```

---

### 2.1. Algorithm 1: BSP Recursive Layout Subdivision (`src/bsp.rs`)
* **Time Complexity**: $O(N)$ where $N$ is total nodes in the subtree (typically $\le 10$).
* **Space Complexity**: $O(D)$ stack space where $D$ is tree depth ($D \le \log_2 N$).

```rust
fn compute_node_layout(&mut self, node_idx: NodeId, bounds: Rect)
```
1. If `node_idx` is `Leaf`: assign `rect = bounds` and return.
2. If `Split { axis, ratio, left, right, .. }`:
   - Calculate divider-deducted space: $\text{available} = \text{bounds.dimension} - 1$.
   - Calculate child 1 size: $\text{dim}_1 = \max(1, \operatorname{round}(\text{available} \times \text{ratio}))$.
   - Calculate child 2 size: $\text{dim}_2 = \text{available} - \text{dim}_1$.
   - Compute $\text{Rect}_1$ and $\text{Rect}_2$ preserving divider spacing.
   - Recursively call `compute_node_layout(left, Rect1)`.
   - Recursively call `compute_node_layout(right, Rect2)`.

---

### 2.2. Algorithm 2: BSP Sibling Node Collapse & Pruning (`src/bsp.rs`)
* **Time Complexity**: $O(\log N)$ to find leaf, $O(1)$ to prune and collapse.
* **Goal**: When pane $P$ closes, collapse its parent split node and give the entire parent bounding box to the surviving sibling.

1. Locate leaf node $L$ corresponding to `target_pane_id`.
2. Retrieve parent split node $S$. If parent is `NULL_NODE`, root is destroyed.
3. Identify surviving sibling $B$ (if $S.\text{left} == L \implies B = S.\text{right}$, else $B = S.\text{left}$).
4. Reparent sibling: $B.\text{set\_parent}(S.\text{parent})$.
5. If sibling $B$ is itself a `Split` node, update its children's parent pointers to $S$'s index.
6. Replace node at index $S$ with sibling $B$.
7. Free nodes $L$ and $B$, adding their indices to `free_list`.
8. Recompute layout for collapsed subtree starting at $S$ using $S$'s original bounding rect.

---

### 2.3. Algorithm 3: Hardware CTZ Damage Bit-Skipping Iterator (`src/damage.rs`)
* **Time Complexity**: $O(K)$ where $K$ is the number of damaged rows. Undamaged rows are skipped in 1 CPU cycle.

```rust
pub fn iter_rows(&self) -> DamageRowIterator
```
1. For each 64-bit word in `words`:
   - While $\text{word} \ne 0$:
     - Find the index of the first dirty row using hardware Count Trailing Zeros:
       $$\text{bit\_offset} = \operatorname{CTZ}(\text{word})$$
       $$\text{row} = \text{word\_idx} \times 64 + \text{bit\_offset}$$
     - Clear the lowest set bit using Brian Kernighan’s bitwise identity:
       $$\text{word} \leftarrow \text{word} \mathbin{\&} (\text{word} - 1)$$
     - Yield `row`.

---

### 2.4. Algorithm 4: Differential SIMD Double-Buffer Diffing with Jump Cost (`src/simd.rs`)
* **Time Complexity**: $O(W)$ per damaged row where $W$ is screen columns.
* **Goal**: Compare `front` vs `back` character cells and emit the absolute minimum number of escape sequence bytes.

```rust
pub fn diff_and_render_rows(...)
```
1. For each `row` in `damage.iter_rows()`:
   - Slice `front_row = front[row * cols .. (row + 1) * cols]`.
   - Slice `back_row = back[row * cols .. (row + 1) * cols]`.
   - **Vectorized Early Exit**: Compare `front_row == back_row` via 128-bit/256-bit SIMD equality check. If identical, advance immediately.
   - Scan for runs of mismatched cells:
     - When matching cells are encountered inside a row, evaluate the **Jump Cost Threshold**:
       $$\text{Jump Cost} = \operatorname{len}(\text{CUP sequence: } \texttt{"\textbackslash x1b[row;colH"}) \approx 6\text{ to }8\text{ bytes}$$
       - If unchanged gap $< 6$ characters: emit the unchanged characters anyway (cheaper than sending an escape sequence).
       - If unchanged gap $\ge 6$ characters: emit cursor jump sequence (`\x1b[row;colH`) to skip the gap.
   - Sync pen attributes: if cell FG/BG/attributes differ from current active terminal state, emit minimal SGR delta (`\x1b[38;2;...m`).
   - Copy `back_row[col] = front_row[col]`.

---

### 2.5. Algorithm 5: Kinetic Motion Pacing & Drag Integration (`src/render_policy.rs`)
* **Time Complexity**: $O(1)$ integer operations.

```rust
pub fn evaluate(&mut self, now: Instant, is_syncing: bool) -> RenderDecision
```
1. If `is_syncing == true` (DEC 2026 Synchronized Update active): return `RenderDecision::Wait`.
2. Compute time decay since last update:
   $$\Delta E = \left\lfloor \frac{\Delta t_{\mu s}}{250} \right\rfloor, \quad E \leftarrow \max(0, E - \Delta E)$$
3. Compute time since last flush: $\Delta t_{\text{render}} = \text{now} - t_{\text{last\_render}}$.
4. **Fast Path Check**:
   If $E \ge 300$ and $\Delta t_{\text{render}} \ge 1\text{ ms}$:
   - Return `RenderDecision::Immediate` (< 200 µs response).
   - On flush complete: dissipate partial impulse: $E \leftarrow \max(0, E - 400)$.
5. **Debounced Batch Check**:
   If $\Delta t_{\text{render}} \ge 8\text{ ms}$:
   - Return `RenderDecision::BatchDebounced` (125 Hz bulk batching).
6. Otherwise: return `RenderDecision::Wait`.

---

### 2.6. Algorithm 6: Asymmetric Weighted Manhattan Spatial Navigation (`src/session.rs`)
* **Time Complexity**: $O(P)$ where $P$ is the number of panes in the active tab (typically $2 \le P \le 6$).

```rust
pub fn focus_pane_direction(&mut self, dx: i32, dy: i32)
```
1. Retrieve bounding box of active pane: $(X_A, Y_A, W_A, H_A)$.
2. For every other candidate pane $C$ in the tab:
   - Check if $C$ lies in the target directional half-plane (e.g. For right: $X_C \ge X_A + W_A$).
   - Compute primary axis edge distance:
     $$\text{dist}_{\text{primary}} = X_C - (X_A + W_A)$$
   - Compute perpendicular axis overlap gap:
     $$\text{gap}_{\text{cross}} = \max(0, \max(Y_A, Y_C) - \min(Y_A + H_A, Y_C + H_C))$$
   - Calculate score:
     $$\text{Score} = 100{,}000 + (\text{dist}_{\text{primary}} \times 10) + (\text{gap}_{\text{cross}} \times 100)$$
3. Switch active focus to the candidate pane with the minimum score.

---

### 2.7. Algorithm 7: Streaming Bracketed Paste Delimiter Assembly (`src/session.rs`)
* **Time Complexity**: $O(B)$ linear scan over incoming chunk bytes.
* **Goal**: Detect `\x1b[200~` and `\x1b[201~` even when split across arbitrary PTY read packet boundaries.

1. Maintain `marker_carry: Vec<u8>` (up to 5 trailing bytes of an incomplete escape marker).
2. Maintain `paste_scan_from: usize` (watermark index into `paste_buf`).
3. When chunk arrives:
   - If `marker_carry` is non-empty, prepend it to the chunk.
   - Scan for start marker (`\x1b[200~`):
     - If found: set `pasting = true`, strip marker bytes, append remainder to `paste_buf`.
   - If `pasting == true`:
     - Search from `paste_scan_from` for end marker (`\x1b[201~`):
       - If found: set `pasting = false`, deliver complete accumulated buffer as one atomic packet to child PTY, clear `paste_buf`.
       - If not found: store trailing matching prefix in `marker_carry` and append rest to `paste_buf`.

---

### 2.8. Algorithm 8: Dual-Layer Process Lifecycle & Orphan Sweep (`src/session.rs`)
* **Time Complexity**: $O(1)$ event-driven reaction.

1. **Layer 1 (Targeted `pidfd` Reactor)**:
   - Each spawned login shell registers a Linux `pidfd` with `calloop` (`epoll`).
   - The microsecond `fish` exits, the kernel marks `pidfd` readable.
   - Callback immediately executes:
     $$\operatorname{killpg}(\text{child\_pid}, \text{SIGHUP})$$
     $$\operatorname{killpg}(\text{child\_pid}, \text{SIGCONT})$$
     $$\operatorname{waitpid}(\text{child\_pid}, \text{WNOHANG})$$
   - Any leaked background daemons (e.g. `npm`, `cargo watch`, `ssh`) holding the slave PTY open are terminated.
   - `close_pane_and_check_exit(pane_id)` collapses the split instantly.
2. **Layer 2 (Global `SIGCHLD` Non-Blocking Sweep)**:
   - Fallback for legacy environments: reaps all pending zombies via `waitpid(-1, WNOHANG)` and performs the identical process group sweep.
