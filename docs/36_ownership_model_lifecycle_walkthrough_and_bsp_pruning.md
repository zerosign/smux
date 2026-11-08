# Document 36: Ownership Structure, Lifecycle Walkthrough, and BSP Pruning

> **Focus**: A complete, step-by-step walkthrough of the multiplexer's ownership model from first principles. Tracing memory layouts, BSP tree transformations, PTY lifecycle, and node pruning across the user's exact scenario: initial launch, adding tabs, splitting horizontally 3 times, splitting a random pane vertically 2 times, and closing panes.

---

## 1. The Core Ownership Hierarchy: Flat Ownership + Index Tree

Before walking through the scenario, here is the golden architectural rule of our Rust design:

### The Separation Rule:
> **The `Tab` owns all `Pane`s in a flat `HashMap<PaneId, Pane>`. The `BspTree` is an index tree of IDs and geometric rectangles that owns NO memory of the panes.**

```
┌────────────────────────────────────────────────────────────────────────┐
│                              SESSION                                   │
│  - host: HostTerminal (stdin, stdout, size: Cols x Rows)               │
│  - active_tab_idx: usize (which tab is currently visible on screen)    │
│  - compositor: Compositor (double-buffer matching host terminal)       │
│  - tab_bar: TabBar (pure UI component)                                 │
│  - loop_handle: LoopHandle<'static, Session>                           │
│  - tabs: Vec<Tab>                                                      │
└───────────────────────────────────┬────────────────────────────────────┘
                                    │ owns
                                    ▼
┌────────────────────────────────────────────────────────────────────────┐
│                                TAB                                     │
│  - id: u32, title: String                                              │
│  - active_pane_id: u32                                                 │
│                                                                        │
│  1. Flat Storage (Owns Data & OS Resources):                           │
│     panes: HashMap<u32, Pane>                                          │
│     ┌──────────────────────────────────────────────────────────────┐   │
│     │ Pane { id, pty_master, token, buffer, viewport, damage }     │   │
│     └──────────────────────────────────────────────────────────────┘   │
│                                                                        │
│  2. Spatial Geometry (Index Tree, Owns Zero Panes):                    │
│     bsp_tree: BspTree                                                  │
│     ┌──────────────────────────────────────────────────────────────┐   │
│     │ nodes: Vec<BspNode> (Arena of Splits and Leaves)             │   │
│     └──────────────────────────────────────────────────────────────┘   │
└────────────────────────────────────────────────────────────────────────┘
```

### Why this design avoids Rust borrow-checker hell:
If a tree structure owns the `Pane` directly (`struct Node { left: Box<Node>, right: Box<Node>, pane: Option<Pane> }`), traversing the tree to resize one pane while reading another pane's buffer triggers catastrophic borrow-checker conflicts.
With **Flat Storage + Index Tree**:
- Accessing a pane is $O(1)$: `tab.panes.get_mut(&pane_id)`.
- Recomputing layout is a pure index traversal that computes `Rect`s without touching PTYs or buffers.
- Dropping a pane is a clean `tab.panes.remove(&pane_id)`.

---

## 2. Step-by-Step Lifecycle Walkthrough

Let us trace the exact scenario described by the user on a standard `foot` terminal ($120\text{ columns} \times 40\text{ rows}$).

---

### Step 0: Initial Launch in `foot` (1 Tab, 1 Pane)

You launch the multiplexer binary inside `foot`.

```text
[Tab Bar: " 1: Main "] (Row 0)
┌────────────────────────────────────────────────────────────────────────┐
│ Pane 1 (Shell)                                                         │
│ Viewport: x: 0, y: 1, w: 120, h: 39                                    │
└────────────────────────────────────────────────────────────────────────┘
```

#### Memory Structure:
```rust
Session {
    screen_cols: 120,
    screen_rows: 40,
    active_tab_idx: 0,
    tabs: vec![
        Tab {
            id: 1,
            title: "Main",
            active_pane_id: 1,
            panes: {
                1: Pane {
                    id: 1,
                    pty_master: OwnedFd(5),
                    buffer: Buffer (VirtualTerminalBuffer, 120 cols, 2000 lines),
                    viewport: Viewport { x: 0, y: 1, width: 120, height: 39 },
                    damage: DamageTracker,
                }
            },
            bsp_tree: BspTree {
                root: 0,
                nodes: vec![
                    BspNode::Leaf { pane_id: 1, rect: Rect(0, 1, 120, 39) }
                ]
            }
        }
    ]
}
```

---

### Step 1: User Adds 1 Tab (`Ctrl+B c`)

User presses `Ctrl+B c`.

```text
[Tab Bar: " 1: Main " | " 2: Shell 2 "*] (Row 0)
┌────────────────────────────────────────────────────────────────────────┐
│ Pane 2 (Shell)                                                         │
│ Viewport: x: 0, y: 1, w: 120, h: 39                                    │
└────────────────────────────────────────────────────────────────────────┘
```

#### What Happens in Memory:
1. `Session.tabs` now has **2 elements**: `tabs[0]` (Tab 1, background) and `tabs[1]` (Tab 2, active).
2. `Session.active_tab_idx` changes from `0` to `1`.
3. `Pane 1` in Tab 0 **remains alive and running**! Its master PTY is still registered in `calloop`. If a compiler job is running in Tab 0, `calloop` will continue reading bytes into `Pane 1`'s buffer in the background without drawing to screen.
4. A new PTY is created for `Pane 2` in Tab 2.

```rust
Session.tabs = vec![
    Tab { id: 1, active_pane_id: 1, panes: { 1: Pane 1 }, bsp_tree: Leaf(1) }, // Background
    Tab { id: 2, active_pane_id: 2, panes: { 2: Pane 2 }, bsp_tree: Leaf(2) }, // Active
];
```

---

### Step 2: Split 3 Times Horizontally on Tab 2 (`Ctrl+B "`)

On Tab 2, the user executes **3 horizontal splits** in sequence:

#### 1st Split (`Ctrl+B "` on Pane 2):
- Spawns `Pane 3`.
- `Leaf(2)` is replaced by a `Split` node:
  - Top child: `Leaf(Pane 2)` (height = 19)
  - Bottom child: `Leaf(Pane 3)` (height = 19)
  - Border separator line at row 20.

#### 2nd Split (`Ctrl+B "` on active Pane 3):
- Spawns `Pane 4`.
- `Leaf(Pane 3)` is replaced by a `Split` node dividing its space into `Pane 3` and `Pane 4`.

#### 3rd Split (`Ctrl+B "` on active Pane 4):
- Spawns `Pane 5`.
- `Leaf(Pane 4)` is replaced by a `Split` node dividing its space into `Pane 4` and `Pane 5`.

#### Visual Layout on `foot`:
```text
[Tab Bar: " 1: Main " | " 2: Shell 2 "*]
┌────────────────────────────────────────────────────────────────────────┐
│ Pane 2 (Shell)                                              (Height: 9)│
├────────────────────────────────────────────────────────────────────────┤
│ Pane 3 (Shell)                                              (Height: 9)│
├────────────────────────────────────────────────────────────────────────┤
│ Pane 4 (Shell)                                              (Height: 9)│
├────────────────────────────────────────────────────────────────────────┤
│ Pane 5 (Shell - Active)                                     (Height: 9)│
└────────────────────────────────────────────────────────────────────────┘
```

#### Memory Structure of Tab 2:
```rust
Tab 2 {
    active_pane_id: 5,
    panes: {
        2: Pane 2,
        3: Pane 3,
        4: Pane 4,
        5: Pane 5,
    },
    bsp_tree: BspTree {
        root: 0,
        nodes: vec![
            /* Node 0 */ BspNode::Split { axis: Horizontal, ratio: 0.25, left: 1, right: 2 },
            /* Node 1 */ BspNode::Leaf { pane_id: 2, rect: Rect(0, 1, 120, 9) },
            /* Node 2 */ BspNode::Split { axis: Horizontal, ratio: 0.33, left: 3, right: 4 },
            /* Node 3 */ BspNode::Leaf { pane_id: 3, rect: Rect(0, 11, 120, 9) },
            /* Node 4 */ BspNode::Split { axis: Horizontal, ratio: 0.50, left: 5, right: 6 },
            /* Node 5 */ BspNode::Leaf { pane_id: 4, rect: Rect(0, 21, 120, 9) },
            /* Node 6 */ BspNode::Leaf { pane_id: 5, rect: Rect(0, 31, 120, 9) },
        ]
    }
}
```

---

### Step 3: Select Random Pane (Pane 3) and Split Vertically 2 Times (`Ctrl+B %`)

User selects `Pane 3` (e.g. clicks it or presses `Ctrl+B k` twice). `active_pane_id` becomes `3`.
User now executes **2 vertical splits** (`Ctrl+B %`):

#### 1st Vertical Split on Pane 3:
- Spawns `Pane 6`.
- `Leaf(Pane 3)` at `Node 3` is replaced by a `Split` node:
  - Left child: `Leaf(Pane 3)` (width = 59)
  - Right child: `Leaf(Pane 6)` (width = 59)

#### 2nd Vertical Split on active Pane 6:
- Spawns `Pane 7`.
- `Leaf(Pane 6)` is replaced by a `Split` node:
  - Left child: `Leaf(Pane 6)` (width = 29)
  - Right child: `Leaf(Pane 7)` (width = 29)

#### Visual Layout on `foot`:
```text
[Tab Bar: " 1: Main " | " 2: Shell 2 "*]
┌────────────────────────────────────────────────────────────────────────┐
│ Pane 2                                                                 │
├─────────────────────┬──────────────────┬───────────────────────────────┤
│ Pane 3 (Cols: 59)   │ Pane 6 (Cols: 29)│ Pane 7 (Cols: 29 - Active)    │
├─────────────────────┴──────────────────┴───────────────────────────────┤
│ Pane 4                                                                 │
├────────────────────────────────────────────────────────────────────────┤
│ Pane 5                                                                 │
└────────────────────────────────────────────────────────────────────────┘
```

#### Memory Structure of Tab 2:
```rust
Tab 2 {
    active_pane_id: 7,
    panes: {
        2: Pane 2,
        3: Pane 3,
        4: Pane 4,
        5: Pane 5,
        6: Pane 6, // newly added!
        7: Pane 7, // newly added!
    },
    // The BSP Tree now has 11 nodes.
    // Node 3 (which was Leaf 3) is now a Vertical Split containing Pane 3 and another Vertical Split of (6 and 7).
}
```
*Key Point*: Notice that `Pane 2`, `Pane 4`, and `Pane 5` were **completely untouched**! Their rectangles and PTY sizes never changed. Only `Pane 3`, `Pane 6`, and `Pane 7` had their geometries calculated.

---

### Step 4: Closing Multiple Panes (Pruning & Collapsing)

Suppose the user now closes `Pane 6` (`Ctrl+B x`), then closes `Pane 7`:

#### Phase A: Closing `Pane 6`
1. **Deregistration from `calloop`**:
   The multiplexer retrieves `pane.token` and calls `loop_handle.remove(pane.token)`. Linux `epoll` stops listening to Pane 6's PTY.
2. **Dropping `Pane 6`**:
   `tab.panes.remove(&6)` drops the struct:
   - `pane.pty_master: OwnedFd` closes $\rightarrow$ Linux kernel immediately sends `SIGHUP` to the child shell in Pane 6, terminating it.
   - `pane.buffer: Buffer` drops $\rightarrow$ `munmap()` frees the double-mapped virtual memory and closes the `memfd`.
3. **Collapsing the BSP Tree (Node Pruning)**:
   - The parent node was: `Split { left: Leaf(6), right: Leaf(7) }`.
   - Since `Leaf(6)` is gone, the parent split node **collapses into `Leaf(7)`**!
   - `Pane 7` now expands to take the entire combined width ($29 + 1 + 29 = 59\text{ cols}$).
4. **PTY Resizing via `TIOCSWINSZ`**:
   `ioctl(pane_7.pty_master, TIOCSWINSZ, &new_size)` is sent to Pane 7. The shell inside Pane 7 immediately knows its terminal widened from 29 to 59 columns.

```text
After closing Pane 6:
├────────────────────────────────────────┬───────────────────────────────┤
│ Pane 3 (Cols: 59)                      │ Pane 7 (Cols: 59 - Expanded!) │
├────────────────────────────────────────┴───────────────────────────────┤
```

#### Phase B: Closing `Pane 7`
1. `Pane 7` is dropped from `tab.panes`.
2. The parent node was: `Split { left: Leaf(3), right: Leaf(7) }`.
3. It collapses into `Leaf(3)`.
4. `Pane 3` expands back to the full window width of $120\text{ columns}$!

```text
After closing Pane 7:
┌────────────────────────────────────────────────────────────────────────┐
│ Pane 2                                                                 │
├────────────────────────────────────────────────────────────────────────┤
│ Pane 3 (Expanded back to 120 Columns!)                                 │
├────────────────────────────────────────────────────────────────────────┤
│ Pane 4                                                                 │
├────────────────────────────────────────────────────────────────────────┤
│ Pane 5                                                                 │
└────────────────────────────────────────────────────────────────────────┘
```

---

## 3. The BSP Tree Arena Implementation in Rust

To make node pruning $O(1)$ without recursion or pointer dangling, `BspTree` is stored as an **arena vector of enum nodes**:

```rust
pub type NodeId = usize;

#[derive(Debug, Clone)]
pub enum BspNode {
    Empty,
    Leaf {
        pane_id: u32,
        rect: Rect,
    },
    Split {
        axis: SplitAxis,
        ratio: f32,
        left: NodeId,
        right: NodeId,
        rect: Rect,
    },
}

#[derive(Debug, Clone)]
pub struct BspTree {
    pub root: NodeId,
    pub nodes: Vec<BspNode>,
}

impl BspTree {
    /// Prune a pane leaf and collapse its parent split node
    pub fn remove_pane(&mut self, target_pane_id: u32) -> Option<u32> {
        let (leaf_id, parent_id) = self.find_leaf_and_parent(self.root, target_pane_id)?;

        let Some(parent_idx) = parent_id else {
            // Target was the only pane (root)
            self.nodes[leaf_id] = BspNode::Empty;
            return None;
        };

        // Determine sibling node
        let sibling_id = match &self.nodes[parent_idx] {
            BspNode::Split { left, right, .. } => {
                if *left == leaf_id { *right } else { *left }
            }
            _ => unreachable!(),
        };

        // Collapse: Replace parent split node with sibling node
        self.nodes[parent_idx] = self.nodes[sibling_id].clone();
        self.nodes[leaf_id] = BspNode::Empty;
        self.nodes[sibling_id] = BspNode::Empty;

        // Return the surviving sibling pane_id to receive active focus
        self.find_first_leaf_pane(parent_idx)
    }
}
```

---

## 4. Summary of Ownership Invariants

1. **`Session` owns `Vec<Tab>`**: Tabs are completely isolated. Closing Tab 2 does not affect Tab 1.
2. **`Tab` owns `HashMap<u32, Pane>`**: Panes are owned in flat storage. Lookups are $O(1)$.
3. **`BspTree` owns only geometry**: Tree nodes store integer IDs (`pane_id: u32`) and bounding `Rect`s.
4. **`Pane` owns OS resources**: Dropping a `Pane` automatically:
   - Closes `pty_master` $\rightarrow$ sends `SIGHUP` to child process.
   - Deregisters token from `calloop` $\rightarrow$ removes fd from Linux `epoll`.
   - Drops `Buffer` $\rightarrow$ unmaps virtual memory via `munmap`.
5. **Pruning is strictly local**: Closing a pane only collapses its immediate parent split node and expands its sibling. The rest of the tree is completely unaffected.
