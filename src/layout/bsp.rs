use crate::layout::geom::cells;

pub type NodeId = usize;
pub const NULL_NODE: NodeId = usize::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GridSize {
    pub width: usize,
    pub height: usize,
}

impl GridSize {
    #[inline]
    #[must_use]
    pub const fn new(width: usize, height: usize) -> Self {
        Self { width, height }
    }

    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    #[inline]
    #[must_use]
    pub const fn area(self) -> usize {
        self.width * self.height
    }

    /// The size as a rect at the origin. The `usize`→`u16` cell crossing is
    /// `Rect::from_cells`' job (saturating), not each caller's `as u16`.
    #[inline]
    #[must_use]
    pub fn as_rect(self) -> Rect {
        Rect::from_cells(0, 0, self.width, self.height)
    }

    #[inline]
    #[must_use]
    pub const fn max_col(self) -> usize {
        self.width.saturating_sub(1)
    }

    #[inline]
    #[must_use]
    pub const fn max_row(self) -> usize {
        self.height.saturating_sub(1)
    }

    #[inline]
    #[must_use]
    pub const fn clamp_col(self, col: usize) -> usize {
        let max_col = self.max_col();
        if col < max_col { col } else { max_col }
    }

    #[inline]
    #[must_use]
    pub const fn clamp_row(self, row: usize) -> usize {
        let max_row = self.max_row();
        if row < max_row { row } else { max_row }
    }

    #[inline]
    #[must_use]
    pub const fn clamp_pos(self, pos: GridPos) -> GridPos {
        GridPos::new(self.clamp_col(pos.col), self.clamp_row(pos.row))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellPx {
    pub width: u16,
    pub height: u16,
}

impl Default for CellPx {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl CellPx {
    pub const DEFAULT: Self = Self {
        width: 8,
        height: 16,
    };

    #[inline]
    #[must_use]
    pub const fn new(width: u16, height: u16) -> Self {
        Self {
            width: if width > 0 { width } else { 1 },
            height: if height > 0 { height } else { 1 },
        }
    }

    #[inline]
    #[must_use]
    pub const fn from_winsize(ws: &rustix::termios::Winsize) -> Self {
        if ws.ws_xpixel > 0 && ws.ws_ypixel > 0 && ws.ws_col > 0 && ws.ws_row > 0 {
            Self::new(ws.ws_xpixel / ws.ws_col, ws.ws_ypixel / ws.ws_row)
        } else {
            Self::DEFAULT
        }
    }

    #[inline]
    #[must_use]
    pub const fn pane_pixels(self, rect: Rect) -> (u16, u16) {
        (
            rect.width.saturating_mul(self.width),
            rect.height.saturating_mul(self.height),
        )
    }

    #[inline]
    #[must_use]
    pub const fn grid_pixels(self, size: GridSize) -> (usize, usize) {
        (
            size.width.saturating_mul(self.width as usize),
            size.height.saturating_mul(self.height as usize),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GridPos {
    pub col: usize,
    pub row: usize,
}

impl GridPos {
    pub const ZERO: Self = Self { col: 0, row: 0 };

    #[inline]
    #[must_use]
    pub const fn new(col: usize, row: usize) -> Self {
        Self { col, row }
    }

    /// Screen coordinates for this cell position (`usize` arithmetic →
    /// `u16` storage, saturating).
    #[inline]
    #[must_use]
    pub fn to_pos(self) -> Pos {
        Pos::new(crate::layout::geom::cells(self.col), crate::layout::geom::cells(self.row))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pos {
    pub col: u16,
    pub row: u16,
}

impl Pos {
    pub const ZERO: Self = Self { col: 0, row: 0 };

    #[inline]
    #[must_use]
    pub const fn new(col: u16, row: u16) -> Self {
        Self { col, row }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl Rect {
    #[must_use]
    pub const fn new(x: u16, y: u16, width: u16, height: u16) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[inline]
    #[must_use]
    pub const fn grid_size(self) -> GridSize {
        GridSize::new(self.width as usize, self.height as usize)
    }

    #[inline]
    #[must_use]
    pub const fn right(self) -> u16 {
        self.x.saturating_add(self.width)
    }

    #[inline]
    #[must_use]
    pub const fn bottom(self) -> u16 {
        self.y.saturating_add(self.height)
    }

    /// Shift into another coordinate space (pane-local content → screen).
    #[inline]
    #[must_use]
    pub const fn translated(self, dx: u16, dy: u16) -> Rect {
        Rect::new(
            self.x.saturating_add(dx),
            self.y.saturating_add(dy),
            self.width,
            self.height,
        )
    }

    #[inline]
    #[must_use]
    pub const fn contains(self, col: u16, row: u16) -> bool {
        col >= self.x && col < self.right() && row >= self.y && row < self.bottom()
    }

    #[inline]
    #[must_use]
    pub const fn contains_1based(self, col_1based: u16, row_1based: u16) -> bool {
        col_1based > self.x
            && col_1based <= self.right()
            && row_1based > self.y
            && row_1based <= self.bottom()
    }

    /// Directional focus score from `self` to `candidate` along `(dir_x, dir_y)`.
    /// Returns `None` if `candidate` is not in that direction; lower is better.
    #[must_use]
    pub fn directional_focus_cost(self, candidate: Rect, dir_x: i32, dir_y: i32) -> Option<i64> {
        #[inline]
        fn axis_focus_cost(
            cur_main: (u16, u16),
            cur_cross: (u16, u16),
            cand_main: (u16, u16),
            cand_cross: (u16, u16),
            forward: bool,
        ) -> Option<i64> {
            let cur_center = i32::from(cur_main.0) + i32::from(cur_main.1) / 2;
            let cand_center = i32::from(cand_main.0) + i32::from(cand_main.1) / 2;
            let in_dir = if forward {
                cand_main.0 > cur_main.0 && cand_center > cur_center
            } else {
                cand_main.0 + cand_main.1 <= cur_main.0 + cur_main.1 && cand_center < cur_center
            };
            if !in_dir {
                return None;
            }
            let edge_dist = i64::from(if forward {
                cand_main.0.saturating_sub(cur_main.0 + cur_main.1)
            } else {
                cur_main.0.saturating_sub(cand_main.0 + cand_main.1)
            });

            let cur_end = cur_cross.0 + cur_cross.1;
            let cand_end = cand_cross.0 + cand_cross.1;
            let overlap = cur_end
                .min(cand_end)
                .saturating_sub(cur_cross.0.max(cand_cross.0));
            if overlap > 0 {
                Some(edge_dist * 10 - i64::from(overlap))
            } else {
                let gap = i64::from(if cand_cross.0 >= cur_end {
                    cand_cross.0 - cur_end
                } else {
                    cur_cross.0 - cand_end
                });
                Some(100_000 + edge_dist * 10 + gap * 100)
            }
        }

        match (dir_x, dir_y) {
            (-1 | 1, 0) => axis_focus_cost(
                (self.x, self.width),
                (self.y, self.height),
                (candidate.x, candidate.width),
                (candidate.y, candidate.height),
                dir_x > 0,
            ),
            (0, -1 | 1) => axis_focus_cost(
                (self.y, self.height),
                (self.x, self.width),
                (candidate.y, candidate.height),
                (candidate.x, candidate.width),
                dir_y > 0,
            ),
            _ => None,
        }
    }

    /// Clips `self` to stay within `bounds`.
    #[inline]
    #[must_use]
    pub fn clip(self, bounds: Rect) -> Rect {
        let x = self.x.max(bounds.x);
        let y = self.y.max(bounds.y);
        let r = self.right().min(bounds.right());
        let b = self.bottom().min(bounds.bottom());
        Rect::new(x, y, r.saturating_sub(x), b.saturating_sub(y))
    }

    /// Translates pane-local `pos` into screen coordinates, clamped to both `self` and `bounds`.
    #[inline]
    #[must_use]
    pub fn clamp_local(self, pos: GridPos, bounds: Rect) -> Pos {
        let max_c = self.width.saturating_sub(1);
        let max_r = self.height.saturating_sub(1);
        let sx = (self.x + cells(pos.col).min(max_c)).min(bounds.right().saturating_sub(1));
        let sy = (self.y + cells(pos.row).min(max_r)).min(bounds.bottom().saturating_sub(1));
        Pos::new(sx, sy)
    }

    /// Converts 1-based terminal mouse coordinates into clamped 0-based pane-local `GridPos`.
    #[inline]
    #[must_use]
    pub fn screen_1based_to_local(self, col: u16, row: u16) -> GridPos {
        let max_col = self.width.saturating_sub(1) as usize;
        let max_row = self.height.saturating_sub(1) as usize;
        let local_col = ((col.saturating_sub(self.x)).saturating_sub(1) as usize).min(max_col);
        let local_row = ((row.saturating_sub(self.y)).saturating_sub(1) as usize).min(max_row);
        GridPos::new(local_col, local_row)
    }

    /// If 1-based terminal `(col, row)` falls inside `self`, returns 1-based pane-local `Pos`.
    #[inline]
    #[must_use]
    pub const fn to_1based_local(self, col: u16, row: u16) -> Option<Pos> {
        if col > self.x && col <= self.right() && row > self.y && row <= self.bottom() {
            Some(Pos::new(col - self.x, row - self.y))
        } else {
            None
        }
    }

    /// Splits `self` along `axis` with a 1-cell divider between the two halves.
    #[inline]
    #[must_use]
    pub fn split_with_divider(self, axis: SplitAxis, ratio: SplitRatio) -> (Rect, Rect) {
        match axis {
            SplitAxis::Horizontal => {
                let available = self.height.saturating_sub(1);
                let h1 = ratio.cells(available);
                let h2 = available.saturating_sub(h1);
                (
                    Rect::new(self.x, self.y, self.width, h1),
                    Rect::new(self.x, self.y + h1 + 1, self.width, h2),
                )
            }
            SplitAxis::Vertical => {
                let available = self.width.saturating_sub(1);
                let w1 = ratio.cells(available);
                let w2 = available.saturating_sub(w1);
                (
                    Rect::new(self.x, self.y, w1, self.height),
                    Rect::new(self.x + w1 + 1, self.y, w2, self.height),
                )
            }
        }
    }
}

/// Where a split line sits, in THOUSANDTHS of the available run (0..=1000).
///
/// Integer on purpose. An `f32` ratio mutated on every drag/resize
/// (`ratio + delta / available`) accumulates representation error, so the
/// same tree resized in a different order can land on different cell counts
/// — a pane one column off is exactly the stale-geometry class this branch
/// removes. Permille keeps the old ergonomics (`SplitRatio::HALF` is the old
/// `0.5`) with exact, order-independent arithmetic and no float in the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SplitRatio(u16);

impl SplitRatio {
    /// Full extent in parts; a ratio is `parts / DENOM`.
    pub const DENOM: u16 = 1_000;
    pub const HALF: Self = Self(Self::DENOM / 2);

    /// Parts per side of the minimum pane size guard (see `resize_split`).
    #[inline]
    #[must_use]
    pub fn from_permille(parts: u16) -> Self {
        Self(parts.min(Self::DENOM))
    }

    #[inline]
    #[must_use]
    pub const fn permille(self) -> u16 {
        self.0
    }

    /// `cells / total`, rounded to the nearest thousandth. Replaces the two
    /// float divisions the drag and resize paths used, and maps a zero-size
    /// run to the neutral half instead of `NaN` (which `clamp` silently turns
    /// into the lower bound, moving panes the user never touched).
    #[inline]
    #[must_use]
    pub fn from_cells(cells: u16, total: u16) -> Self {
        if total == 0 {
            return Self::HALF;
        }
        let parts =
            (u32::from(cells) * u32::from(Self::DENOM) + u32::from(total) / 2) / u32::from(total);
        Self(u16::try_from(parts).unwrap_or(u16::MAX).min(Self::DENOM))
    }

    /// Cells on the near side of an `available`-cell run. At least 1, matching
    /// the previous `.max(1.0)`: a zero-cell pane is not a pane, and the far
    /// side absorbs the remainder via `saturating_sub`.
    #[inline]
    #[must_use]
    pub fn cells(self, available: u16) -> u16 {
        let exact = (u32::from(available) * u32::from(self.0) + u32::from(Self::DENOM) / 2)
            / u32::from(Self::DENOM);
        u16::try_from(exact).unwrap_or(u16::MAX).max(1)
    }

    /// Keeps at least `min` cells on both sides of the split.
    #[inline]
    #[must_use]
    pub fn clamp_min(self, min: Self) -> Self {
        Self(self.0.clamp(min.0, Self::DENOM - min.0))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitAxis {
    Horizontal, // Split vertically into Top and Bottom (horizontal split line)
    Vertical,   // Split horizontally into Left and Right (vertical split line)
}

impl SplitAxis {
    /// Size of the NEW (second) pane when `area` is split evenly with the
    /// one-cell divider — derived from `Rect::split_with_divider`, the same
    /// authority BSP uses, instead of a parallel `(n - 1) / 2` at each call
    /// site that only matched for certain ratios.
    #[inline]
    #[must_use]
    pub fn second_pane_size(self, area: GridSize) -> GridSize {
        let rect = area.as_rect();
        let (_, second) = rect.split_with_divider(self, SplitRatio::HALF);
        second.grid_size()
    }

    /// Computes a clamped `SplitRatio` from a 0-based pointer position `(col_0, row_0)`
    /// dragging the divider inside `bounds`, or `None` if `bounds` is too small.
    #[must_use]
    pub fn drag_ratio(self, bounds: Rect, col_0: u16, row_0: u16) -> Option<SplitRatio> {
        let (available, offset, min_cells) = match self {
            SplitAxis::Vertical => (
                bounds.width.saturating_sub(1),
                col_0.saturating_sub(bounds.x),
                4,
            ),
            SplitAxis::Horizontal => (
                bounds.height.saturating_sub(1),
                row_0.saturating_sub(bounds.y),
                2,
            ),
        };
        (available >= min_cells * 2).then(|| {
            SplitRatio::from_cells(offset.clamp(min_cells, available - min_cells), available)
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitLine {
    pub axis: SplitAxis,
    pub rect: Rect,
    pub is_active: bool,
}

#[inline]
const fn divider_rect(axis: SplitAxis, left_rect: Rect, split_rect: Rect) -> Rect {
    match axis {
        SplitAxis::Vertical => Rect::new(left_rect.right(), split_rect.y, 1, split_rect.height),
        SplitAxis::Horizontal => Rect::new(split_rect.x, left_rect.bottom(), split_rect.width, 1),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeDirection {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BspNode<T = u32> {
    Empty,
    Leaf {
        id: T,
        parent: NodeId,
        rect: Rect,
    },
    Split {
        axis: SplitAxis,
        ratio: SplitRatio,
        parent: NodeId,
        left: NodeId,
        right: NodeId,
        rect: Rect,
    },
}

impl<T> BspNode<T> {
    #[must_use]
    pub fn parent(&self) -> NodeId {
        match self {
            BspNode::Empty => NULL_NODE,
            // Every non-empty node carries a parent the same way.
            BspNode::Leaf { parent, .. } | BspNode::Split { parent, .. } => *parent,
        }
    }

    pub fn set_parent(&mut self, new_parent: NodeId) {
        match self {
            BspNode::Empty => {}
            BspNode::Leaf { parent, .. } | BspNode::Split { parent, .. } => *parent = new_parent,
        }
    }

    #[must_use]
    pub fn bound(&self) -> Rect {
        match self {
            BspNode::Empty => Rect::new(0, 0, 0, 0),
            BspNode::Leaf { rect, .. } | BspNode::Split { rect, .. } => *rect,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BspError<T = u32> {
    TargetNotFound(T),
    TooSmall { axis: SplitAxis, available: u16 },
    NoParentSplit(T),
}

impl<T: std::fmt::Display> std::fmt::Display for BspError<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BspError::TargetNotFound(id) => write!(f, "Target leaf {id} not found"),
            BspError::TooSmall { axis, available } => {
                write!(
                    f,
                    "Space {available} too small to split along {axis:?}"
                )
            }
            BspError::NoParentSplit(id) => {
                write!(f, "Target leaf {id} has no parent split")
            }
        }
    }
}

impl<T: std::fmt::Debug + std::fmt::Display> std::error::Error for BspError<T> {}

#[derive(Debug, Clone)]
pub struct BspArena<T = u32> {
    root: NodeId,
    nodes: Vec<BspNode<T>>,
    free_list: Vec<NodeId>,
}

impl<T: Copy + Eq> BspArena<T> {
    #[must_use]
    pub fn empty() -> Self {
        Self {
            root: NULL_NODE,
            nodes: Vec::new(),
            free_list: Vec::new(),
        }
    }

    #[must_use]
    pub fn new(id: T, rect: Rect) -> Self {
        let mut arena = Self::empty();
        arena.root = arena.alloc_node(BspNode::Leaf {
            id,
            parent: NULL_NODE,
            rect,
        });
        arena
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.root == NULL_NODE
    }

    fn alloc_node(&mut self, node: BspNode<T>) -> NodeId {
        if let Some(id) = self.free_list.pop() {
            self.nodes[id] = node;
            id
        } else {
            let id = self.nodes.len();
            self.nodes.push(node);
            id
        }
    }

    #[must_use]
    pub fn find_leaf(&self, target: T) -> Option<NodeId> {
        self.nodes.iter().position(|n| match n {
            BspNode::Leaf { id, .. } => *id == target,
            _ => false,
        })
    }

    #[must_use]
    pub fn contains(&self, curr: NodeId, target: T) -> bool {
        if curr >= self.nodes.len() {
            return false;
        }
        match &self.nodes[curr] {
            BspNode::Empty => false,
            BspNode::Leaf { id, .. } => *id == target,
            BspNode::Split { left, right, .. } => {
                self.contains(*left, target) || self.contains(*right, target)
            }
        }
    }

    /// Splits `target` along `axis` with `ratio`, returning `(first_rect, second_rect)`.
    ///
    /// # Errors
    /// Returns [`BspError::TargetNotFound`] if `target` is absent, or
    /// [`BspError::TooSmall`] if fewer than 2 cells remain along `axis`.
    pub fn split(
        &mut self,
        target: T,
        new_id: T,
        axis: SplitAxis,
        ratio: SplitRatio,
    ) -> Result<(Rect, Rect), BspError<T>> {
        let leaf_idx = self
            .find_leaf(target)
            .ok_or(BspError::TargetNotFound(target))?;
        let (old_parent, old_rect) = match &self.nodes[leaf_idx] {
            BspNode::Leaf { parent, rect, .. } => (*parent, *rect),
            _ => unreachable!(),
        };

        // Split rect
        let available = match axis {
            SplitAxis::Horizontal => old_rect.height.saturating_sub(1),
            SplitAxis::Vertical => old_rect.width.saturating_sub(1),
        };
        if available < 2 {
            return Err(BspError::TooSmall { axis, available });
        }
        let (rect1, rect2) = old_rect.split_with_divider(axis, ratio);

        let left_idx = self.alloc_node(BspNode::Leaf {
            id: target,
            parent: leaf_idx,
            rect: rect1,
        });

        let right_idx = self.alloc_node(BspNode::Leaf {
            id: new_id,
            parent: leaf_idx,
            rect: rect2,
        });

        self.nodes[leaf_idx] = BspNode::Split {
            axis,
            ratio,
            parent: old_parent,
            left: left_idx,
            right: right_idx,
            rect: old_rect,
        };

        Ok((rect1, rect2))
    }

    pub fn remove(&mut self, target: T) -> Option<T> {
        let leaf_idx = self.find_leaf(target)?;
        let parent_idx = self.nodes[leaf_idx].parent();

        if parent_idx == NULL_NODE {
            // Target was the only leaf (root)
            self.nodes[leaf_idx] = BspNode::Empty;
            self.free_list.push(leaf_idx);
            self.root = NULL_NODE;
            return None;
        }

        let parent_node = self.nodes[parent_idx].clone();
        let (sibling_idx, parent_rect, grand_parent) = match parent_node {
            BspNode::Split {
                left,
                right,
                rect,
                parent,
                ..
            } => {
                let sib = if left == leaf_idx { right } else { left };
                (sib, rect, parent)
            }
            _ => unreachable!(),
        };

        // Collapse: Replace parent split node with sibling node
        let mut sibling_node = self.nodes[sibling_idx].clone();
        sibling_node.set_parent(grand_parent);

        // If sibling was a Split node, update its children's parent pointers to parent_idx
        if let BspNode::Split { left, right, .. } = &sibling_node {
            let left_id = *left;
            let right_id = *right;
            self.nodes[left_id].set_parent(parent_idx);
            self.nodes[right_id].set_parent(parent_idx);
        }

        self.nodes[parent_idx] = sibling_node;
        self.nodes[leaf_idx] = BspNode::Empty;
        self.nodes[sibling_idx] = BspNode::Empty;
        self.free_list.push(leaf_idx);
        self.free_list.push(sibling_idx);

        // Recompute bounds for the collapsed subtree
        self.compute_node_layout(parent_idx, parent_rect);

        // Return the surviving sibling leaf id to receive focus
        self.first_leaf(parent_idx)
    }

    fn parent_of(&self, node_idx: NodeId) -> Option<NodeId> {
        let p = self.nodes.get(node_idx)?.parent();
        (p != NULL_NODE && p < self.nodes.len()).then_some(p)
    }

    /// Returns the immediate parent split axis for `target`, if any.
    #[must_use]
    pub fn parent_split_axis(&self, target: T) -> Option<SplitAxis> {
        let leaf_idx = self.find_leaf(target)?;
        let parent_idx = self.parent_of(leaf_idx)?;
        match self.nodes[parent_idx] {
            BspNode::Split { axis, .. } => Some(axis),
            _ => None,
        }
    }

    /// Toggle the immediate parent split axis of `target` between Horizontal and Vertical.
    ///
    /// # Errors
    /// Returns [`BspError::TargetNotFound`] if `target` is absent,
    /// [`BspError::NoParentSplit`] if it is the root leaf, or
    /// [`BspError::TooSmall`] if the parent rect cannot split on the flipped axis.
    pub fn toggle_split_axis(&mut self, target: T) -> Result<SplitAxis, BspError<T>> {
        let leaf_idx = self
            .find_leaf(target)
            .ok_or(BspError::TargetNotFound(target))?;
        let parent_idx = self
            .parent_of(leaf_idx)
            .ok_or(BspError::NoParentSplit(target))?;

        if let BspNode::Split {
            axis,
            ratio,
            parent,
            left,
            right,
            rect,
        } = self.nodes[parent_idx]
        {
            let new_axis = match axis {
                SplitAxis::Horizontal => SplitAxis::Vertical,
                SplitAxis::Vertical => SplitAxis::Horizontal,
            };

            // Check if available space along the new axis satisfies minimum size
            let available = match new_axis {
                SplitAxis::Horizontal => rect.height.saturating_sub(1),
                SplitAxis::Vertical => rect.width.saturating_sub(1),
            };
            if available < 2 {
                return Err(BspError::TooSmall {
                    axis: new_axis,
                    available,
                });
            }

            self.nodes[parent_idx] = BspNode::Split {
                axis: new_axis,
                ratio,
                parent,
                left,
                right,
                rect,
            };
            self.compute_node_layout(parent_idx, rect);
            Ok(new_axis)
        } else {
            Err(BspError::NoParentSplit(target))
        }
    }

    /// Swap the order of sibling subtrees inside the immediate parent split of `target`.
    ///
    /// # Errors
    /// Returns [`BspError::TargetNotFound`] if `target` is absent or
    /// [`BspError::NoParentSplit`] if it has no parent split node.
    pub fn swap_sibling(&mut self, target: T) -> Result<(), BspError<T>> {
        let leaf_idx = self
            .find_leaf(target)
            .ok_or(BspError::TargetNotFound(target))?;
        let parent_idx = self
            .parent_of(leaf_idx)
            .ok_or(BspError::NoParentSplit(target))?;

        if let BspNode::Split {
            axis,
            ratio,
            parent,
            left,
            right,
            rect,
        } = self.nodes[parent_idx]
        {
            self.nodes[parent_idx] = BspNode::Split {
                axis,
                ratio,
                parent,
                left: right,
                right: left,
                rect,
            };
            self.compute_node_layout(parent_idx, rect);
            Ok(())
        } else {
            Err(BspError::NoParentSplit(target))
        }
    }

    /// Returns the divider node id, split axis, and bounding rect when `(col, row)` hits a divider.
    #[must_use]
    pub fn find_divider_at(&self, col: u16, row: u16) -> Option<(NodeId, SplitAxis, Rect)> {
        if self.root == NULL_NODE {
            return None;
        }
        self.find_divider_in_node(self.root, col, row)
    }

    fn find_divider_in_node(
        &self,
        node_idx: NodeId,
        col: u16,
        row: u16,
    ) -> Option<(NodeId, SplitAxis, Rect)> {
        if node_idx >= self.nodes.len() {
            return None;
        }
        match &self.nodes[node_idx] {
            BspNode::Empty | BspNode::Leaf { .. } => None,
            BspNode::Split {
                axis,
                left,
                right,
                rect,
                ..
            } => {
                let left_id = *left;
                let right_id = *right;
                let left_rect = self.nodes[left_id].bound();
                let split_axis = *axis;

                // Check child subtrees first so deeper/nested dividers take precedence
                if let Some(res) = self.find_divider_in_node(left_id, col, row) {
                    return Some(res);
                }
                if let Some(res) = self.find_divider_in_node(right_id, col, row) {
                    return Some(res);
                }

                if divider_rect(split_axis, left_rect, *rect).contains(col, row) {
                    return Some((node_idx, split_axis, *rect));
                }
                None
            }
        }
    }

    pub fn for_each_split_line(&self, active: T, mut f: impl FnMut(SplitLine)) {
        self.visit_split_lines(self.root, active, &mut f);
    }

    fn visit_split_lines(
        &self,
        node_id: NodeId,
        active: T,
        f: &mut impl FnMut(SplitLine),
    ) {
        if node_id >= self.nodes.len() {
            return;
        }
        if let BspNode::Split {
            axis,
            left,
            right,
            rect,
            ..
        } = &self.nodes[node_id]
        {
            let left_rect = self.nodes[*left].bound();
            let is_active =
                self.contains(*left, active) || self.contains(*right, active);
            f(SplitLine {
                axis: *axis,
                rect: divider_rect(*axis, left_rect, *rect),
                is_active,
            });
            self.visit_split_lines(*left, active, f);
            self.visit_split_lines(*right, active, f);
        }
    }

    pub fn resize_split(&mut self, node_idx: NodeId, new_ratio: SplitRatio) {
        if node_idx >= self.nodes.len() {
            return;
        }
        let (rect, axis) = match &mut self.nodes[node_idx] {
            BspNode::Split {
                ratio, rect, axis, ..
            } => {
                let available = match axis {
                    SplitAxis::Vertical => rect.width.saturating_sub(1),
                    SplitAxis::Horizontal => rect.height.saturating_sub(1),
                };
                let min_cells = match axis {
                    SplitAxis::Vertical => 4,
                    SplitAxis::Horizontal => 2,
                };
                let clamped = if available >= 2 * min_cells {
                    new_ratio.clamp_min(SplitRatio::from_cells(min_cells, available))
                } else {
                    SplitRatio::HALF
                };
                *ratio = clamped;
                (*rect, *axis)
            }
            _ => return,
        };
        let _ = axis;
        self.compute_node_layout(node_idx, rect);
    }

    pub fn resize_leaf(&mut self, target: T, dir: ResizeDirection, delta: u16) -> bool {
        let Some(leaf_idx) = self.find_leaf(target) else {
            return false;
        };

        let target_axis = match dir {
            ResizeDirection::Left | ResizeDirection::Right => SplitAxis::Vertical,
            ResizeDirection::Up | ResizeDirection::Down => SplitAxis::Horizontal,
        };

        let mut curr = leaf_idx;
        while let Some(parent_idx) = self.parent_of(curr) {
            if let BspNode::Split {
                axis, ratio, rect, ..
            } = self.nodes[parent_idx]
                && axis == target_axis
            {
                let available = match axis {
                    SplitAxis::Vertical => rect.width.saturating_sub(1),
                    SplitAxis::Horizontal => rect.height.saturating_sub(1),
                };
                let min_cells = match axis {
                    SplitAxis::Vertical => 4,
                    SplitAxis::Horizontal => 2,
                };
                if available < 2 * min_cells {
                    return false;
                }

                // `delta` is a CELL count, so the edit is done in cells
                // and converted to a ratio once. Applying it to the stored
                // ratio instead (the old float path) adjusts a quantity
                // that only approximates the pane's real width: "resize by
                // 10" drifted by whatever the ratio representation error
                // happened to be.
                let current = ratio.cells(available);
                let target = match dir {
                    ResizeDirection::Right | ResizeDirection::Down => current.saturating_add(delta),
                    ResizeDirection::Left | ResizeDirection::Up => current.saturating_sub(delta),
                };
                self.resize_split(parent_idx, SplitRatio::from_cells(target, available));
                return true;
            }
            curr = parent_idx;
        }

        false
    }

    pub fn compute_layout(&mut self, bounds: Rect) {
        if self.root != NULL_NODE {
            self.compute_node_layout(self.root, bounds);
        }
    }

    fn compute_node_layout(&mut self, node_idx: NodeId, bounds: Rect) {
        if node_idx >= self.nodes.len() {
            return;
        }
        match self.nodes[node_idx] {
            BspNode::Empty => {}
            BspNode::Leaf { id, parent, .. } => {
                self.nodes[node_idx] = BspNode::Leaf {
                    id,
                    parent,
                    rect: bounds,
                };
            }
            BspNode::Split {
                axis,
                ratio,
                parent,
                left,
                right,
                ..
            } => {
                let (rect1, rect2) = bounds.split_with_divider(axis, ratio);
                self.nodes[node_idx] = BspNode::Split {
                    axis,
                    ratio,
                    parent,
                    left,
                    right,
                    rect: bounds,
                };
                self.compute_node_layout(left, rect1);
                self.compute_node_layout(right, rect2);
            }
        }
    }

    #[must_use]
    pub fn first_leaf(&self, curr: NodeId) -> Option<T> {
        if curr >= self.nodes.len() {
            return None;
        }
        match &self.nodes[curr] {
            BspNode::Empty => None,
            BspNode::Leaf { id, .. } => Some(*id),
            BspNode::Split { left, .. } => self.first_leaf(*left),
        }
    }

    #[must_use]
    pub fn collect_leaf_rects(&self) -> Vec<(T, Rect)> {
        let mut results = Vec::new();
        if self.root != NULL_NODE {
            self.collect_leaf_rects_helper(self.root, &mut results);
        }
        results
    }

    fn collect_leaf_rects_helper(&self, curr: NodeId, results: &mut Vec<(T, Rect)>) {
        if curr >= self.nodes.len() {
            return;
        }
        match &self.nodes[curr] {
            BspNode::Empty => {}
            BspNode::Leaf { id, rect, .. } => {
                results.push((*id, *rect));
            }
            BspNode::Split { left, right, .. } => {
                self.collect_leaf_rects_helper(*left, results);
                self.collect_leaf_rects_helper(*right, results);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bsp_arena_index_split_and_pruning() {
        let mut arena = BspArena::new(1, Rect::new(0, 0, 120, 40));
        assert_eq!(
            arena.collect_leaf_rects(),
            vec![(1, Rect::new(0, 0, 120, 40))]
        );

        let (r1, r2) = arena
            .split(1, 2, SplitAxis::Horizontal, SplitRatio::HALF)
            .unwrap();
        assert_eq!(r1, Rect::new(0, 0, 120, 20));
        assert_eq!(r2, Rect::new(0, 21, 120, 19));

        let (r2_new, r3) = arena
            .split(2, 3, SplitAxis::Vertical, SplitRatio::HALF)
            .unwrap();
        assert_eq!(r2_new, Rect::new(0, 21, 60, 19));
        assert_eq!(r3, Rect::new(61, 21, 59, 19));

        let active = arena.remove(3);
        assert_eq!(active, Some(2));

        let rects_after_p3 = arena.collect_leaf_rects();
        assert_eq!(rects_after_p3[1], (2, Rect::new(0, 21, 120, 19)));

        let active2 = arena.remove(2);
        assert_eq!(active2, Some(1));
        assert_eq!(
            arena.collect_leaf_rects(),
            vec![(1, Rect::new(0, 0, 120, 40))]
        );
    }

    #[test]
    fn test_bsp_divider_hit_testing_and_resizing() {
        let mut arena = BspArena::new(1, Rect::new(0, 0, 120, 40));
        let (r1, r2) = arena
            .split(1, 2, SplitAxis::Vertical, SplitRatio::HALF)
            .unwrap();
        // r1: (0, 0, 60, 40), r2: (61, 0, 59, 40) -> vertical divider at col 60
        assert_eq!(r1.width, 60);
        assert_eq!(r2.x, 61);

        // Divider is at col 60, rows 0..40
        assert_eq!(
            arena.find_divider_at(60, 10),
            Some((arena.root, SplitAxis::Vertical, Rect::new(0, 0, 120, 40)))
        );
        assert_eq!(arena.find_divider_at(59, 10), None);
        assert_eq!(arena.find_divider_at(61, 10), None);

        // Drag divider to col 80
        let available = 119u16;
        let new_ratio = SplitRatio::from_cells(80, available);
        arena.resize_split(arena.root, new_ratio);
        let leaves = arena.collect_leaf_rects();
        assert_eq!(leaves[0].1.width, 80);
        assert_eq!(leaves[1].1.x, 81);
        assert_eq!(leaves[1].1.width, 39);

        // Resize leaf 1 Left by 10 cols
        assert!(arena.resize_leaf(1, ResizeDirection::Left, 10));
        let leaves2 = arena.collect_leaf_rects();
        assert_eq!(leaves2[0].1.width, 70);
        assert_eq!(leaves2[1].1.x, 71);
        assert_eq!(leaves2[1].1.width, 49);
    }

    #[test]
    fn test_toggle_split_axis_horizontal_to_vertical_and_back() {
        let mut arena = BspArena::new(1, Rect::new(0, 0, 120, 40));
        let (r1, r2) = arena
            .split(1, 2, SplitAxis::Horizontal, SplitRatio::HALF)
            .unwrap();
        assert_eq!(r1, Rect::new(0, 0, 120, 20));
        assert_eq!(r2, Rect::new(0, 21, 120, 19));
        assert_eq!(arena.parent_split_axis(1), Some(SplitAxis::Horizontal));
        assert_eq!(arena.parent_split_axis(2), Some(SplitAxis::Horizontal));

        // 1. Toggle from Horizontal -> Vertical
        let new_axis = arena.toggle_split_axis(2).expect("toggle should succeed");
        assert_eq!(new_axis, SplitAxis::Vertical);
        assert_eq!(arena.parent_split_axis(1), Some(SplitAxis::Vertical));
        assert_eq!(arena.parent_split_axis(2), Some(SplitAxis::Vertical));

        let rects_v = arena.collect_leaf_rects();
        assert_eq!(rects_v[0].1, Rect::new(0, 0, 60, 40));
        assert_eq!(rects_v[1].1, Rect::new(61, 0, 59, 40));

        // 2. Toggle back from Vertical -> Horizontal
        let new_axis2 = arena.toggle_split_axis(1).expect("toggle should succeed");
        assert_eq!(new_axis2, SplitAxis::Horizontal);
        let rects_h = arena.collect_leaf_rects();
        assert_eq!(rects_h[0].1, Rect::new(0, 0, 120, 20));
        assert_eq!(rects_h[1].1, Rect::new(0, 21, 120, 19));
    }

    #[test]
    fn test_swap_sibling_panes() {
        let mut arena = BspArena::new(1, Rect::new(0, 0, 120, 40));
        arena
            .split(1, 2, SplitAxis::Vertical, SplitRatio::HALF)
            .unwrap();

        let rects = arena.collect_leaf_rects();
        assert_eq!(rects[0], (1, Rect::new(0, 0, 60, 40)));
        assert_eq!(rects[1], (2, Rect::new(61, 0, 59, 40)));

        // Swap order: 2 should now be left, 1 right!
        arena.swap_sibling(1).expect("swap should succeed");

        let rects_swapped = arena.collect_leaf_rects();
        assert_eq!(rects_swapped[0], (2, Rect::new(0, 0, 60, 40)));
        assert_eq!(rects_swapped[1], (1, Rect::new(61, 0, 59, 40)));
    }

    #[test]
    fn test_toggle_split_axis_too_small_guard() {
        // Create an arena that is very narrow (only 2 columns wide)
        let mut arena = BspArena::new(1, Rect::new(0, 0, 2, 40));
        arena
            .split(1, 2, SplitAxis::Horizontal, SplitRatio::HALF)
            .unwrap();

        // Toggling to Vertical requires at least 3 columns (available >= 2)
        let res = arena.toggle_split_axis(1);
        assert!(matches!(
            res,
            Err(BspError::TooSmall {
                axis: SplitAxis::Vertical,
                ..
            })
        ));
    }
}
