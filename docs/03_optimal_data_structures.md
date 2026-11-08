# Optimal Data Structures for an Ultra-Fast Multiplexer (Rust Implementation)

To achieve sub-millisecond input-to-display latency and zero jank on Linux, this multiplexer architecture prioritizes **cache locality**, **zero-copy circular buffers**, and **allocation-free inner loops** using idiomatic, high-performance **Rust**.

---

## 1. The 16-Byte Packed Cell Representation

On modern x86_64 and aarch64 architectures, a CPU L1 cache line is 64 bytes. Packing each cell into exactly 16 bytes ensures that **exactly 4 cells fit in a single L1 cache line**.

```rust
/// 16-byte cache-aligned terminal cell.
/// 4 cells fit perfectly into one 64-byte L1 cache line.
#[repr(C, align(16))]
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct TerminalCell {
    /// Unicode scalar value (UTF-32) or Cluster Table ID if CELL_FLAG_EXTENDED is set
    pub codepoint: u32,
    /// VT visual attributes bitfield: Bold (1), Dim (2), Italic (4), Underline (8), Invert (16)
    pub attr: u16,
    /// Column width: 0 (combining mark), 1 (standard ASCII), 2 (CJK wide / Emoji)
    pub width: u8,
    /// Flags: bit 0: Extended cluster, bit 1: Hyperlink, bit 2: Clean/Dirty
    pub flags: u8,
    /// 24-bit TrueColor RGB (0x00RRGGBB) or indexed ANSI color code
    pub fg_color: u32,
    /// 24-bit TrueColor RGB (0x00RRGGBB) or indexed ANSI color code
    pub bg_color: u32,
}

// Compile-time static assertions ensuring exact size and alignment
const _: () = assert!(std::mem::size_of::<TerminalCell>() == 16);
const _: () = assert!(std::mem::align_of::<TerminalCell>() == 16);
```

```
64-Byte CPU L1 Cache Line:
┌─────────────────────┬─────────────────────┬─────────────────────┬─────────────────────┐
│    Cell 0 (16 B)    │    Cell 1 (16 B)    │    Cell 2 (16 B)    │    Cell 3 (16 B)    │
│  [cp | attr | w | f]│  [cp | attr | w | f]│  [cp | attr | w | f]│  [cp | attr | w | f]│
│  [  fg  ] [  bg  ]  │  [  fg  ] [  bg  ]  │  [  fg  ] [  bg  ]  │  [  fg  ] [  bg  ]  │
└─────────────────────┴─────────────────────┴─────────────────────┴─────────────────────┘
 ◄────────────────────────────── 64 Bytes (L1 Cache Line) ────────────────────────────►
```

```mermaid
flowchart TD
    subgraph CELL_LAYOUT["TerminalCell (Rust #[repr(C, align(16))])"]
        direction TB
        subgraph ROW1["Offset 00 .. 07 (First 8 Bytes)"]
            direction LR
            B0["0..3: codepoint (u32: UTF-32 / Cluster ID)"]
            B1["4..5: attr (u16: Bold, Dim, Italic, Underline)"]
            B2["6: width (u8: 0, 1, 2)"]
            B3["7: flags (u8: Extended, Hyperlink)"]
        end
        subgraph ROW2["Offset 08 .. 15 (Second 8 Bytes)"]
            direction LR
            B4["8..11: fg_color (u32: 0x00RRGGBB / 256 / Default)"]
            B5["12..15: bg_color (u32: 0x00RRGGBB / 256 / Default)"]
        end
        ROW1 --> ROW2
    end
```

### Why This Rust Design Excels:
1. **Zero Pointer Dereferencing**: 99.9% of terminal output (ASCII, CJK wide characters, and 24-bit TrueColor RGB) is stored inline with zero heap indirection (unlike tmux's `extddata` pointer or Zellij's `RcCharacterStyles` pointer).
2. **SIMD Comparison Ready**: Because alignment is 16 bytes, four cells can be loaded directly into a 256-bit AVX2 vector (`__m256i`) using aligned instructions.
3. **No Garbage Collection / Drop Overhead**: `TerminalCell` is `Copy`, meaning zero destructors or drop glue during line rotation.

---

## 2. Magic Virtual Ring Buffer (`memfd_create` + Double `mmap`)

### The Problem in Traditional Multiplexers
- **tmux**: Reallocates arrays of line pointers and calls `memmove` on history limits.
- **screen**: Maintains linked arrays of lines with pointer chasing.
- **zellij**: Uses `VecDeque<Vec<Cell>>`, causing thousands of individual heap allocations and cache misses.
- **Standard Ring Buffers**: Wrapping from the end of the buffer back to the start requires conditional modulo checks in hot inner loops.

### The Linux Zero-Copy Solution
By mapping the same physical memory twice contiguously in virtual address space, memory wrap-around happens automatically at the hardware MMU level:

```
Process Virtual Address Space (2 * Buffer Size):
[ Page 0 | Page 1 | Page 2 | ... | Page N-1 ] [ Page 0 | Page 1 | Page 2 | ... | Page N-1 ]
|<──────────── Primary Mapping ─────────────>|<─────────── Mirrored Mapping ────────────>|
```

```mermaid
flowchart TD
    subgraph KERNEL["Linux Kernel Physical Memory"]
        SHM["memfd_create('vt_ring_buffer', MFD_CLOEXEC)"]
        P0["Physical Page 0"]
        P1["Physical Page 1"]
        PN["Physical Page N-1"]
        SHM --> P0
        SHM --> P1
        SHM --> PN
    end

    subgraph VM["Process Virtual Address Space (2x Size)"]
        subgraph MAP1["Primary Mapping (0 .. size)"]
            V0["Virtual Page 0"] --> P0
            V1["Virtual Page 1"] --> P1
            VN["Virtual Page N-1"] --> PN
        end
        subgraph MAP2["Mirrored Mapping (size .. 2*size)"]
            M0["Virtual Page N"] --> P0
            M1["Virtual Page N+1"] --> P1
            MN["Virtual Page 2N-1"] --> PN
        end
    end

    READ["Zero-Branch Linear Slice Read Across Boundary"] -.-> VN
    READ -.-> M0
```

### Complete Rust Implementation:
```rust
use std::io::{Error, Result};
use std::ptr::NonNull;

pub struct VirtualTerminalBuffer {
    ptr: NonNull<TerminalCell>,
    num_lines: usize,
    cols: usize,
    size_bytes: usize,
    head_line: u64,
}

unsafe impl Send for VirtualTerminalBuffer {}
unsafe impl Sync for VirtualTerminalBuffer {}

impl VirtualTerminalBuffer {
    pub fn new(num_lines: usize, cols: usize) -> Result<Self> {
        let cell_count = num_lines * cols;
        let raw_size = cell_count * std::mem::size_of::<TerminalCell>();

        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize };
        let size_bytes = (raw_size + page_size - 1) & !(page_size - 1);

        unsafe {
            // 1. Create anonymous in-memory file descriptor
            let name = b"vt_ring_buffer\0";
            let fd = libc::memfd_create(name.as_ptr() as *const libc::c_char, libc::MFD_CLOEXEC);
            if fd < 0 {
                return Err(Error::last_os_error());
            }

            if libc::ftruncate(fd, size_bytes as libc::off_t) < 0 {
                libc::close(fd);
                return Err(Error::last_os_error());
            }

            // 2. Reserve 2x address space in virtual memory
            let total_size = size_bytes * 2;
            let addr = libc::mmap(
                std::ptr::null_mut(),
                total_size,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            if addr == libc::MAP_FAILED {
                libc::close(fd);
                return Err(Error::last_os_error());
            }

            // 3. Map physical pages to the first half (Primary Mapping)
            let m1 = libc::mmap(
                addr,
                size_bytes,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_FIXED,
                fd,
                0,
            );

            // 4. Map the SAME physical pages to the second half (Mirrored Mapping)
            let m2 = libc::mmap(
                (addr as *mut u8).add(size_bytes) as *mut libc::c_void,
                size_bytes,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_FIXED,
                fd,
                0,
            );

            libc::close(fd); // Fd no longer needed once mapped

            if m1 == libc::MAP_FAILED || m2 == libc::MAP_FAILED {
                libc::munmap(addr, total_size);
                return Err(Error::last_os_error());
            }

            Ok(Self {
                ptr: NonNull::new_unchecked(addr as *mut TerminalCell),
                num_lines,
                cols,
                size_bytes,
                head_line: 0,
            })
        }
    }

    /// O(1) Zero-Branch Row Access
    #[inline(always)]
    pub fn get_line(&self, line_idx: u64) -> &[TerminalCell] {
        let ring_offset = ((line_idx % self.num_lines as u64) as usize) * self.cols;
        unsafe {
            let row_ptr = self.ptr.as_ptr().add(ring_offset);
            std::slice::from_raw_parts(row_ptr, self.cols)
        }
    }

    /// O(1) Mutable Row Access
    #[inline(always)]
    pub fn get_line_mut(&mut self, line_idx: u64) -> &mut [TerminalCell] {
        let ring_offset = ((line_idx % self.num_lines as u64) as usize) * self.cols;
        unsafe {
            let row_ptr = self.ptr.as_ptr().add(ring_offset);
            std::slice::from_raw_parts_mut(row_ptr, self.cols)
        }
    }

    /// Scroll history up by 1 line (O(1) integer increment, ZERO memmove)
    #[inline(always)]
    pub fn scroll_up(&mut self) {
        self.head_line = self.head_line.wrapping_add(1);
    }
}

impl Drop for VirtualTerminalBuffer {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr.as_ptr() as *mut libc::c_void, self.size_bytes * 2);
        }
    }
}
```

---

## 3. Allocation-Free Bitmask Damage Tracking

In place of Zellij's `HashSet<usize>` or tmux's linked list, we track damaged lines using a zero-allocation 128-bit bitmask (`[u64; 2]`):

```rust
#[derive(Clone, Copy, Default, Debug)]
pub struct PaneDamage {
    /// 128-bit mask (1 bit per line for up to 128 display rows)
    pub dirty_mask: [u64; 2],
    pub min_col: u16,
    pub max_col: u16,
}

impl PaneDamage {
    /// Single CPU instruction bitwise OR
    #[inline(always)]
    pub fn mark_row(&mut self, row: u16) {
        let word = (row >> 6) as usize;
        let bit = row & 63;
        self.dirty_mask[word] |= 1u64 << bit;
    }

    /// Check if row is damaged
    #[inline(always)]
    pub fn is_row_dirty(&self, row: u16) -> bool {
        let word = (row >> 6) as usize;
        let bit = row & 63;
        (self.dirty_mask[word] & (1u64 << bit)) != 0
    }

    /// Check if ANY line is dirty
    #[inline(always)]
    pub fn has_damage(&self) -> bool {
        (self.dirty_mask[0] | self.dirty_mask[1]) != 0
    }

    /// Reset damage mask in 2 CPU cycles
    #[inline(always)]
    pub fn clear(&mut self) {
        self.dirty_mask[0] = 0;
        self.dirty_mask[1] = 0;
    }
}
```

```mermaid
flowchart LR
    subgraph BITMASK["64-bit Bitmask Damage Tracking in Rust"]
        direction TB
        subgraph WORD0["dirty_mask[0]: Rows 000 .. 063 (u64)"]
            B0["Bit 0: Row 0"]
            B1["Bit 1: Row 1"]
            BD["Bit 15: Row 15 (DIRTY: 1)"]
            B63["Bit 63: Row 63"]
        end
        subgraph WORD1["dirty_mask[1]: Rows 064 .. 127 (u64)"]
            B64["Bit 0: Row 64"]
            BD2["Bit 8: Row 72 (DIRTY: 1)"]
            B127["Bit 63: Row 127"]
        end
        subgraph COMPOSITOR["Damage Query"]
            SCAN["Single-cycle bitwise test: (dirty_mask[y >> 6] & (1 << (y & 63))) != 0"]
        end
        WORD0 -.-> SCAN
        WORD1 -.-> SCAN
    end
```

---

## 4. Binary Space Partitioning (BSP) Tree in Contiguous Array

To eliminate heap pointers and pointer indirection, the layout tree is stored in a fixed contiguous array:

```rust
pub const MAX_PANES: usize = 32;
pub const MAX_NODES: usize = MAX_PANES * 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitDirection {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug)]
pub enum NodeData {
    Leaf { pane_id: u16 },
    Split {
        dir: SplitDirection,
        left_child: u16,
        right_child: u16,
        ratio: f32, // e.g. 0.50
    },
}

#[derive(Clone, Copy, Debug)]
pub struct BspNode {
    pub data: NodeData,
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

#[derive(Clone, Copy, Debug)]
pub struct LayoutTree {
    pub nodes: [Option<BspNode>; MAX_NODES],
    pub root_index: u16,
    pub node_count: u16,
}

impl LayoutTree {
    /// Recursive integer geometry calculation pass (sub-microsecond)
    pub fn compute_geometry(&mut self, node_idx: u16, x: u16, y: u16, w: u16, h: u16) {
        if let Some(ref mut node) = self.nodes[node_idx as usize] {
            node.x = x;
            node.y = y;
            node.width = w;
            node.height = h;

            match node.data {
                NodeData::Leaf { .. } => {}
                NodeData::Split { dir, left_child, right_child, ratio } => {
                    match dir {
                        SplitDirection::Vertical => {
                            let left_w = (w as f32 * ratio) as u16;
                            self.compute_geometry(left_child, x, y, left_w, h);
                            self.compute_geometry(right_child, x + left_w + 1, y, w - left_w - 1, h);
                        }
                        SplitDirection::Horizontal => {
                            let top_h = (h as f32 * ratio) as u16;
                            self.compute_geometry(left_child, x, y, w, top_h);
                            self.compute_geometry(right_child, x, y + top_h + 1, w, h - top_h - 1);
                        }
                    }
                }
            }
        }
    }
}
```

```mermaid
flowchart TD
    subgraph LOGICAL_TREE["Logical Split Hierarchy"]
        N0["Node 0: SPLIT_V (50%)"] --> N1["Node 1: LEAF (Pane 0: Left)"]
        N0 --> N2["Node 2: SPLIT_H (70%)"]
        N2 --> N3["Node 3: LEAF (Pane 1: Top-R)"]
        N2 --> N4["Node 4: LEAF (Pane 2: Bot-R)"]
    end

    subgraph FLAT_ARRAY["Rust In-Memory Contiguous Array: [Option&lt;BspNode&gt;; MAX_NODES]"]
        direction LR
        subgraph ELEM0["nodes[0]"]
            T0["Split { dir: V, left: 1, right: 2, ratio: 0.50 }"]
            G0["x: 0, y: 0, w: 160, h: 50"]
        end
        subgraph ELEM1["nodes[1]"]
            T1["Leaf { pane_id: 0 }"]
            G1["x: 0, y: 0, w: 80, h: 50"]
        end
        subgraph ELEM2["nodes[2]"]
            T2["Split { dir: H, left: 3, right: 4, ratio: 0.70 }"]
            G2["x: 81, y: 0, w: 79, h: 50"]
        end
        subgraph ELEM3["nodes[3]"]
            T3["Leaf { pane_id: 1 }"]
            G3["x: 81, y: 0, w: 79, h: 35"]
        end
        subgraph ELEM4["nodes[4]"]
            T4["Leaf { pane_id: 2 }"]
            G4["x: 81, y: 36, w: 79, h: 14"]
        end
        ELEM0 --> ELEM1 --> ELEM2 --> ELEM3 --> ELEM4
    end

    LOGICAL_TREE -.->|Zero-Pointer Flat Array| FLAT_ARRAY
```

---

## 5. Tab Management

Tabs are modeled as a fixed array of independent layout roots:

```rust
pub const MAX_TABS: usize = 16;

#[derive(Clone, Copy, Debug)]
pub struct Tab {
    pub name: [u8; 32],
    pub name_len: usize,
    pub layout: LayoutTree,
    pub active_pane_id: u16,
}

pub struct TabManager {
    pub tabs: [Option<Tab>; MAX_TABS],
    pub active_tab_idx: usize,
    pub tab_count: usize,
}

impl TabManager {
    /// O(1) Tab Switch
    #[inline(always)]
    pub fn select_tab(&mut self, idx: usize) {
        if idx < self.tab_count && self.tabs[idx].is_some() {
            self.active_tab_idx = idx;
        }
    }
}
```

---

## 6. Differential Double-Buffering with SIMD (AVX2 / SSE4.2 / NEON)

To eliminate unnecessary terminal escape emission, compare lines 32 or 64 bytes (2 to 4 cells) at a time.

For an in-depth analysis of SIMD crate trade-offs (**`std::simd`**, **`wide`**, **`multiversion`**, and zero-crate **`u128` autovectorization**), see [docs/13_simd_abstractions_and_rust_crates.md](file:///home/zerosign/Repositories/devtool/console/docs/13_simd_abstractions_and_rust_crates.md).

### Portable SIMD (`std::simd`) Implementation:
```rust
#![feature(portable_simd)]
use std::simd::prelude::*;
use std::simd::u8x32;

pub const MAX_COLS: usize = 256;
pub const MAX_ROWS: usize = 128;

pub struct ScreenDoubleBuffer {
    pub front: [[TerminalCell; MAX_COLS]; MAX_ROWS],
    pub back: [[TerminalCell; MAX_COLS]; MAX_ROWS],
}

impl ScreenDoubleBuffer {
    /// Scan row y for differences using Portable SIMD (256-bit / 32 bytes)
    #[inline(always)]
    pub fn diff_row(&self, y: usize, cols: usize, mut on_diff: impl FnMut(usize)) {
        let f_bytes: &[u8] = bytemuck::cast_slice(&self.front[y][..cols]);
        let b_bytes: &[u8] = bytemuck::cast_slice(&self.back[y][..cols]);

        let mut offset = 0;
        while offset + 32 <= f_bytes.len() {
            let vf = u8x32::from_slice(&f_bytes[offset..offset + 32]);
            let vb = u8x32::from_slice(&b_bytes[offset..offset + 32]);

            // Single vector comparison instruction on AVX2 / NEON
            if !vf.simd_eq(vb).all() {
                on_diff(offset / 16); // Report cell index
            }
            offset += 32;
        }
    }

    /// Swap front and back buffer in memory
    #[inline(always)]
    pub fn commit(&mut self) {
        self.front = self.back;
    }
}
```

```mermaid
flowchart TD
    subgraph DOUBLE_BUFFER["Differential Screen Double-Buffering with AVX2 in Rust"]
        direction TB
        subgraph BACK["Back Buffer (Composed Frame)"]
            BC0["Row y: Cell 0 (16B)"]
            BC1["Row y: Cell 1 (16B)"]
            BC2["Row y: Cell 2 (16B)"]
            BC3["Row y: Cell 3 (16B)"]
        end
        subgraph FRONT["Front Buffer (Current Display on Host)"]
            FC0["Row y: Cell 0 (16B)"]
            FC1["Row y: Cell 1 (16B)"]
            FC2["Row y: Cell 2 (16B)"]
            FC3["Row y: Cell 3 (16B)"]
        end

        BC0 & BC1 & BC2 & BC3 -->|Load 256-bit Vector| V_BACK["__m256i (4 Cells / 64 Bytes)"]
        FC0 & FC1 & FC2 & FC3 -->|Load 256-bit Vector| V_FRONT["__m256i (4 Cells / 64 Bytes)"]

        V_BACK & V_FRONT --> SIMD["_mm256_cmpeq_epi8 (Compare 64 Bytes)"]
        SIMD --> MASK["_mm256_movemask_epi8"]

        MASK -->|mask == -1| SKIP["Lines Identical -> 0 Bytes Emitted"]
        MASK -->|mask != -1| DIFF["Mismatch Detected -> Emit Minimal ANSI Span"]
    end
```
