//! Tiled layout — engine-authoritative n-ary tiling, behind the [`Layout`] trait.
//!
//! Unlike [`Floating`](super::floating::Floating), where the `Space` *is* the
//! model and clients own their geometry, Tiled is **authoritative**: it owns a
//! COSMIC-shaped n-ary [`Tree`] of [`Split`](Node::Split)/[`Leaf`](Node::Leaf)
//! nodes, decides every managed window's rect, and pushes that size onto the
//! client via an xdg `configure`. The window obeys; it does not negotiate.
//!
//! ## Why the tree is keyed by [`WinId`], not [`Window`]
//! The whole geometry pipeline is structured to be **unit-testable without a
//! `Display` or a `Window`**:
//!
//! - The tree stores only [`WinId`]s in its leaves and mints [`NodeId`]s
//!   internally.
//! - [`Tiled::compute`] is a pure function `area -> Vec<(WinId, Rectangle)>`: it
//!   walks the tree and lays out rects with a fixed [`GAP`] gutter, touching no
//!   compositor state.
//! - [`Tiled::diff`] is the pure configure-diff: given the freshly computed
//!   rects it returns only the ones whose geometry *changed* vs the per-window
//!   cache, which is exactly what must be re-`configure`d.
//!
//! [`Tiled::arrange`] is then the only method that touches the live `Space`: it
//! calls `compute`, resolves each `WinId` back to its `Window` via the per-window
//! [`WindowState`](super::WindowState) on the surface's `UserDataMap`, maps it at
//! the computed origin, and sends a pending configure **only** for the windows
//! `diff` flagged as changed — avoiding the configure storms a naive
//! "configure-everything-every-frame" arrange would cause once tiling runs on
//! every map/unmap/output-resize.

use std::collections::{HashMap, HashSet};

use smithay::desktop::{Space, Window};
use smithay::utils::{Logical, Point, Rectangle, Size};

use super::{
    set_placement, window_state, DropZone, Gutter, Layout, LayoutArea, LayoutSnapshot, NodeId,
    Orientation, Placement, PointerAction, Side, TabBar, TabSegment, WinId,
};

/// Inset applied around and between tiles, in logical pixels. A single knob: it
/// is subtracted as a half-gap on every interior edge of every leaf, so adjacent
/// tiles end up `GAP` px apart — and the whole grid is inset by a further `GAP`
/// from the work-area edge, so the margin around the outside MATCHES the gutters
/// inside it. Bumping this is the only change needed to retune spacing.
static GAP_PX: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(4);

/// Set the tile gutter width (config `layout.gap`, px). Applied by
/// [`TheCore::with_layout`](crate::state) before every layout pass.
pub fn set_gap(px: i32) {
    // Rounded UP to even: the layout splits the gap half-and-half between
    // neighbors, so an odd width would round down twice (5 -> 4, 1 -> 0)
    // while gutter hit-testing still used the requested width.
    let even = ((px.clamp(0, 128) + 1) / 2) * 2;
    GAP_PX.store(even, std::sync::atomic::Ordering::Relaxed);
}

/// The current tile gutter width.
fn gap() -> i32 {
    GAP_PX.load(std::sync::atomic::Ordering::Relaxed)
}

/// Default split axis for a freshly created two-window split. Horizontal =
/// side-by-side (the new window opens to the right of the focused one).
const DEFAULT_ORIENTATION: Orientation = Orientation::Horizontal;

/// Extra px around a gutter's `GAP`-wide strip that still counts as a grab, so the
/// 4px gap between tiles is comfortably clickable.
const GUTTER_GRAB_SLOP: i32 = 6;

/// Height (px) of a stack's tab strip, reserved at the top of the tile; the active
/// window fills the rest.
const TAB_BAR_H: i32 = 28;

/// Fraction of the work-area width the FIRST window keeps in the spiral/dwindle
/// strategies (dwm's `mfact`; 0.5 = a clean first half-split).
const MFACT: f32 = 0.5;

/// How a [`Tiled`] layout turns its window set into rects. `Bsp` is the editable
/// n-ary tree (today's default, the only resizable one); the rest are stateless
/// "dynamic" layouts computed purely from the ordered window list (dwm-style), so
/// they have fixed ratios and no draggable gutters.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum TilingStrategy {
    /// Binary space partition — the editable, gutter-resizable n-ary tree.
    #[default]
    Bsp,
    /// Equal cells along the wider axis ("all in a row").
    Rows,
    /// Every window fills the work area; the topmost is visible (dwm `monocle`).
    Monocle,
    /// Fibonacci spiral — regions wind around the centre (dwm `spiral`, s=0).
    Spiral,
    /// Fibonacci dwindle — regions cascade toward a corner (dwm `dwindle`, s=1).
    Dwindle,
}

/// A node in the tiling [`Tree`]. Either an interior `Split` with N children and
/// N matching `sizes` weights, or a `Leaf` holding one window's [`WinId`].
#[derive(Clone, Debug, PartialEq)]
enum Node {
    /// Interior node: `children` laid out along `orientation`, each taking a
    /// fraction `sizes[i] / sum(sizes)` of the span. `children.len() ==
    /// sizes.len()` is an invariant maintained by every mutator.
    Split {
        orientation: Orientation,
        children: Vec<NodeId>,
        sizes: Vec<f32>,
    },
    /// A managed window.
    Leaf { win: WinId },
    /// A stack of windows sharing one tile (browser-tab style). Only `wins[active]`
    /// shows (in the tile under a tab strip); the others are hidden. Invariant:
    /// `wins.len() >= 2` and `active < wins.len()` — a 1-window stack collapses back
    /// to a [`Leaf`].
    Stack { wins: Vec<WinId>, active: usize },
}

/// COSMIC-shaped n-ary tiling tree, keyed entirely by [`WinId`] / [`NodeId`] so
/// it is pure and unit-testable without any compositor objects.
#[derive(Debug, Default)]
struct Tree {
    nodes: HashMap<NodeId, Node>,
    /// Reverse index `WinId -> leaf NodeId`, kept in sync with the `Leaf` nodes
    /// so `forget`/lookup are O(1).
    leaves: HashMap<WinId, NodeId>,
    root: Option<NodeId>,
    /// Monotonic [`NodeId`] source, minted internally (never reused, so stale
    /// `Placement::Tiled(node)` ids can't alias a new node).
    next_id: NodeId,
}

impl Tree {
    fn mint(&mut self) -> NodeId {
        self.next_id += 1;
        self.next_id
    }

    /// Insert `win` as a new leaf next to the *focused* leaf (or, if the tree is
    /// empty, as the root). Returns the new leaf's [`NodeId`].
    ///
    /// Policy (matches the brief): split the focused leaf, or append to the root
    /// split. Concretely:
    /// - empty tree -> `win` becomes the root leaf.
    /// - root is a leaf -> wrap it and `win` in a fresh `DEFAULT_ORIENTATION`
    ///   split (the classic 50/50 first split).
    /// - focused leaf's parent is a split with the default orientation -> append
    ///   `win` as another equal-weight child of that split (n-ary growth).
    /// - otherwise -> replace the focused leaf in-place with a new split of
    ///   `[focused, win]`.
    fn insert(&mut self, win: WinId, focus: Option<WinId>) -> NodeId {
        let leaf_id = self.mint();
        self.nodes.insert(leaf_id, Node::Leaf { win });
        self.leaves.insert(win, leaf_id);

        let Some(root) = self.root else {
            self.root = Some(leaf_id);
            return leaf_id;
        };

        // Resolve the LEAF we're splitting beside: the focused window's leaf if it
        // exists, else any leaf descendant of root. Never fall back to `root`
        // itself when it is a Split — that would wrap the whole layout in a new
        // 50/50 split and steal half the workspace from every existing window.
        let target = focus
            .and_then(|w| self.leaves.get(&w).copied())
            .filter(|&id| id != leaf_id)
            .or_else(|| self.first_leaf_under(root))
            .unwrap_or(root);

        match self.parent_of(target) {
            // Target's parent is a default-orientation split: grow it n-ary by
            // appending an equal-weight child.
            Some((parent, _idx))
                if matches!(
                    self.nodes.get(&parent),
                    Some(Node::Split { orientation, .. }) if *orientation == DEFAULT_ORIENTATION
                ) =>
            {
                if let Some(Node::Split {
                    children, sizes, ..
                }) = self.nodes.get_mut(&parent)
                {
                    let equal = if sizes.is_empty() {
                        1.0
                    } else {
                        sizes.iter().sum::<f32>() / sizes.len() as f32
                    };
                    children.push(leaf_id);
                    sizes.push(equal);
                }
            }
            // Target is the root leaf (no parent): wrap root + new leaf in a split.
            None => {
                let split = self.mint();
                self.nodes.insert(
                    split,
                    Node::Split {
                        orientation: DEFAULT_ORIENTATION,
                        children: vec![target, leaf_id],
                        sizes: vec![1.0, 1.0],
                    },
                );
                self.root = Some(split);
            }
            // Target sits inside a split of a different orientation: replace it
            // in-place with a nested split of [target, new].
            Some((parent, idx)) => {
                let split = self.mint();
                self.nodes.insert(
                    split,
                    Node::Split {
                        orientation: DEFAULT_ORIENTATION,
                        children: vec![target, leaf_id],
                        sizes: vec![1.0, 1.0],
                    },
                );
                if let Some(Node::Split { children, .. }) = self.nodes.get_mut(&parent) {
                    children[idx] = split;
                }
            }
        }

        leaf_id
    }

    /// The first leaf at or below `id` (depth-first). Used as the insertion target
    /// when there is no valid focus, so we never split beside an interior `Split`.
    fn first_leaf_under(&self, id: NodeId) -> Option<NodeId> {
        self.first_leaf_under_depth(id, 0)
    }

    fn first_leaf_under_depth(&self, id: NodeId, depth: u32) -> Option<NodeId> {
        if depth > MAX_TREE_DEPTH {
            tracing::error!(
                id,
                "first_leaf_under: tree too deep — cyclic/corrupt, bailing"
            );
            return None;
        }
        match self.nodes.get(&id)? {
            // A Stack is a terminal tile too — a valid thing to split beside.
            Node::Leaf { .. } | Node::Stack { .. } => Some(id),
            Node::Split { children, .. } => children
                .iter()
                .find_map(|&c| self.first_leaf_under_depth(c, depth + 1)),
        }
    }

    /// All leaf `WinId`s in depth-first (left-to-right visual) order — the ordered
    /// window list the non-BSP [`TilingStrategy`]s tile over.
    fn collect_leaves(&self) -> Vec<WinId> {
        let mut out = Vec::with_capacity(self.leaves.len());
        if let Some(root) = self.root {
            self.collect_leaves_into(root, &mut out, 0);
        }
        out
    }

    fn collect_leaves_into(&self, id: NodeId, out: &mut Vec<WinId>, depth: u32) {
        if depth > MAX_TREE_DEPTH {
            tracing::error!(
                id,
                "collect_leaves: tree too deep — cyclic/corrupt tree, bailing"
            );
            return;
        }
        match self.nodes.get(&id) {
            Some(Node::Leaf { win }) => out.push(*win),
            // A stack is one slot for the dynamic strategies — its active window.
            Some(Node::Stack { wins, active }) => {
                if let Some(w) = wins.get(*active) {
                    out.push(*w);
                }
            }
            Some(Node::Split { children, .. }) => {
                for &c in children {
                    self.collect_leaves_into(c, out, depth + 1);
                }
            }
            None => {}
        }
    }

    /// Find `(parent_split_id, index_in_parent)` for `id`, or `None` if `id` is
    /// the root (or absent).
    fn parent_of(&self, id: NodeId) -> Option<(NodeId, usize)> {
        for (&nid, node) in &self.nodes {
            if let Node::Split { children, .. } = node {
                if let Some(idx) = children.iter().position(|&c| c == id) {
                    return Some((nid, idx));
                }
            }
        }
        None
    }

    /// Remove `win`. If it lives in a [`Stack`](Node::Stack), pop it from the stack
    /// (collapsing the stack back to a [`Leaf`](Node::Leaf) when one window remains);
    /// otherwise drop its leaf node and collapse a now-single-child split. No-op if
    /// `win` is absent.
    fn remove(&mut self, win: WinId) {
        let Some(node_id) = self.leaves.remove(&win) else {
            return;
        };

        // Stacked window: pop it from the stack rather than deleting the node.
        if matches!(self.nodes.get(&node_id), Some(Node::Stack { .. })) {
            let mut collapse_to = None;
            let mut empty = false;
            if let Some(Node::Stack { wins, active }) = self.nodes.get_mut(&node_id) {
                if let Some(pos) = wins.iter().position(|&w| w == win) {
                    wins.remove(pos);
                }
                if *active >= wins.len() {
                    *active = wins.len().saturating_sub(1);
                }
                match wins.len() {
                    0 => empty = true,
                    1 => collapse_to = Some(wins[0]),
                    _ => {}
                }
            }
            if let Some(only) = collapse_to {
                // One window left: a stack of one is just a leaf. The survivor's
                // leaves entry already points at this node id, so it stays valid.
                self.nodes.insert(node_id, Node::Leaf { win: only });
            } else if empty {
                self.nodes.remove(&node_id);
                self.detach_from_parent(node_id);
            }
            return;
        }

        // Plain leaf: remove the node and collapse its parent.
        self.nodes.remove(&node_id);
        self.detach_from_parent(node_id);
    }

    /// Unlink `node` from its parent split (dropping the matching size weight) and
    /// collapse that split; or clear the root if `node` was it.
    fn detach_from_parent(&mut self, node: NodeId) {
        let Some((parent, idx)) = self.parent_of(node) else {
            self.root = None;
            return;
        };
        if let Some(Node::Split {
            children, sizes, ..
        }) = self.nodes.get_mut(&parent)
        {
            children.remove(idx);
            sizes.remove(idx);
        }
        self.collapse(parent);
    }

    /// If `split` now has exactly one child, splice that child up into `split`'s
    /// own slot (or promote it to root) and drop the redundant split node. Then
    /// renormalise whatever split now holds the survivors.
    fn collapse(&mut self, split: NodeId) {
        let Some(Node::Split { children, .. }) = self.nodes.get(&split) else {
            return;
        };

        if children.len() == 1 {
            let only = children[0];
            match self.parent_of(split) {
                Some((grandparent, gidx)) => {
                    if let Some(Node::Split { children, .. }) = self.nodes.get_mut(&grandparent) {
                        children[gidx] = only;
                    }
                    self.nodes.remove(&split);
                    // The grandparent's child set is unchanged in length, only one
                    // slot was rewired, so its sizes stay valid — nothing to
                    // renormalise there.
                }
                None => {
                    // `split` was the root: its lone child becomes the new root.
                    self.root = Some(only);
                    self.nodes.remove(&split);
                }
            }
        } else {
            self.normalize(split);
        }
    }

    /// Rescale a split's `sizes` so they sum to the child count (mean 1.0),
    /// preserving relative proportions. Keeps weights from drifting toward zero
    /// across many add/remove cycles. No-op for non-splits or zero-sum weights.
    fn normalize(&mut self, split: NodeId) {
        if let Some(Node::Split {
            children, sizes, ..
        }) = self.nodes.get_mut(&split)
        {
            debug_assert_eq!(children.len(), sizes.len());
            let total: f32 = sizes.iter().sum();
            if total > 0.0 {
                let scale = children.len() as f32 / total;
                for s in sizes.iter_mut() {
                    *s *= scale;
                }
            }
        }
    }

    /// The number of managed leaves.
    fn len(&self) -> usize {
        self.leaves.len()
    }

    /// Drop every leaf whose window is not in `live`, collapsing single-child
    /// splits as it goes. `forget` normally removes a leaf on `toplevel_destroyed`,
    /// but this keeps the tree honest if a window vanishes without it — otherwise a
    /// dead leaf would keep reserving tile space in `compute`.
    fn retain_leaves(&mut self, live: &HashSet<WinId>) {
        let dead: Vec<WinId> = self
            .leaves
            .keys()
            .copied()
            .filter(|w| !live.contains(w))
            .collect();
        for w in dead {
            self.remove(w);
        }
    }

    /// Move the split ratio at `split`'s `boundary` gap (between `children[boundary]`
    /// and `children[boundary + 1]`) by `delta_fraction` of the split's total span:
    /// the boundary edge shifts by exactly `delta_fraction * span`. The two adjacent
    /// children's combined weight is preserved (so other children don't move), and
    /// neither is allowed below [`MIN_FRACTION`] of the split. Other splits and the
    /// gap's non-adjacent siblings are untouched.
    fn resize_boundary(&mut self, split: NodeId, boundary: usize, delta_fraction: f32) {
        const MIN_FRACTION: f32 = 0.05;
        // Reject a NaN/inf delta (would persist NaN weights and poison every future
        // layout) before touching anything.
        if !delta_fraction.is_finite() {
            return;
        }
        let Some(Node::Split { sizes, .. }) = self.nodes.get_mut(&split) else {
            return;
        };
        // Need two adjacent children at `boundary`; the `len() < 2` guard also
        // keeps `len() - 1` from underflowing and `boundary + 1` from overflowing.
        if sizes.len() < 2 || boundary >= sizes.len() - 1 {
            return;
        }
        let total: f32 = sizes.iter().sum();
        if total <= 0.0 {
            return;
        }
        let min = MIN_FRACTION * total;
        let combined = sizes[boundary] + sizes[boundary + 1];
        // If the pair is already smaller than two minimums, just halve it; otherwise
        // clamp the moved child into [min, combined - min] (a valid range there).
        let new_a = if combined <= 2.0 * min {
            combined * 0.5
        } else {
            (sizes[boundary] + delta_fraction * total).clamp(min, combined - min)
        };
        sizes[boundary] = new_a;
        sizes[boundary + 1] = combined - new_a;
    }

    /// The window a terminal node represents — a leaf's window, or a stack's active
    /// window. `None` for a split.
    fn win_of(&self, id: NodeId) -> Option<WinId> {
        match self.nodes.get(&id)? {
            Node::Leaf { win } => Some(*win),
            Node::Stack { wins, active } => wins.get(*active).copied(),
            Node::Split { .. } => None,
        }
    }

    /// Replace leaf `target` in-place with a 2-child split of `target` and a fresh
    /// leaf for `new_win`, placing `new_win` on `side` of `target`. Left/Right →
    /// side-by-side (horizontal split); Top/Bottom → stacked (vertical split). The
    /// drag-to-tile cousin of [`insert`](Self::insert)'s replace-with-split arms.
    fn split_leaf(&mut self, target: NodeId, new_win: WinId, side: Side) {
        let new_leaf = self.mint();
        self.nodes.insert(new_leaf, Node::Leaf { win: new_win });
        self.leaves.insert(new_win, new_leaf);

        let orientation = match side {
            Side::Left | Side::Right => Orientation::Horizontal,
            Side::Top | Side::Bottom => Orientation::Vertical,
            Side::Center => DEFAULT_ORIENTATION,
        };
        // new_win goes BEFORE target for Left/Top, AFTER for Right/Bottom/Center.
        let children = match side {
            Side::Left | Side::Top => vec![new_leaf, target],
            _ => vec![target, new_leaf],
        };

        // Resolve target's parent BEFORE inserting the new split. `parent_of` scans
        // every node, so if the split (which already lists `target` as a child) were
        // in `nodes` first, the scan could return the split itself — splicing it into
        // its own children (a cycle) or skipping the root promotion. Same ordering
        // discipline as `insert`.
        let parent = self.parent_of(target);

        let split = self.mint();
        self.nodes.insert(
            split,
            Node::Split {
                orientation,
                children,
                sizes: vec![1.0, 1.0],
            },
        );

        match parent {
            Some((parent, idx)) => {
                if let Some(Node::Split { children, .. }) = self.nodes.get_mut(&parent) {
                    children[idx] = split;
                }
            }
            None => self.root = Some(split),
        }
    }

    /// Move `dragged` next to leaf `target`, on `side`: pull it out of its current
    /// spot (collapsing as needed) then split `target` with it. No-op if `dragged`
    /// isn't managed or `target` vanished.
    fn relocate(&mut self, dragged: WinId, target: NodeId, side: Side) {
        if !self.leaves.contains_key(&dragged) {
            return;
        }
        self.remove(dragged);
        // `remove` only ever reparents `target` (collapse keeps the leaf node), so
        // its NodeId stays valid — but guard against the degenerate empty-tree case.
        if self.nodes.contains_key(&target) {
            self.split_leaf(target, dragged, side);
        } else {
            self.insert(dragged, None);
        }
    }

    /// Stack `dragged` onto terminal node `target` (a leaf becomes a 2-window stack;
    /// an existing stack gains a member). `dragged` is pulled out of its current spot
    /// first, and becomes the active (front) tab. No-op if `dragged` isn't managed or
    /// `target` isn't a terminal (leaf/stack) tile.
    fn stack_onto(&mut self, target: NodeId, dragged: WinId) {
        if !self.leaves.contains_key(&dragged) {
            return;
        }
        // Validate `target` is a terminal BEFORE removing `dragged` — otherwise a
        // split/missing target would leave `dragged` evicted from the tree (lost).
        // Also bail if `dragged` is ALREADY in this target (its own leaf, or already
        // a tab of this stack): removing then re-adding could collapse the stack and
        // lose the window.
        let existing = match self.nodes.get(&target) {
            Some(Node::Stack { wins, .. }) => {
                if wins.contains(&dragged) {
                    return;
                }
                None
            }
            Some(Node::Leaf { win }) if *win == dragged => return,
            Some(Node::Leaf { win }) => Some(*win),
            _ => return, // a split (or gone) — can't stack onto it
        };

        // Safe now: removing `dragged` elsewhere only collapses splits, never deletes
        // a different terminal `target`.
        self.remove(dragged);
        match existing {
            None => {
                if let Some(Node::Stack { wins, active }) = self.nodes.get_mut(&target) {
                    wins.push(dragged);
                    *active = wins.len() - 1;
                }
            }
            Some(existing) => {
                self.nodes.insert(
                    target,
                    Node::Stack {
                        wins: vec![existing, dragged],
                        active: 1,
                    },
                );
            }
        }
        self.leaves.insert(dragged, target);
    }

    /// Pop `win` out of the stack it lives in, re-inserting it as its own tile beside
    /// that stack (a vertical split to its right). No-op if `win` isn't stacked.
    fn detach(&mut self, win: WinId) {
        let Some(&node_id) = self.leaves.get(&win) else {
            return;
        };
        if !matches!(self.nodes.get(&node_id), Some(Node::Stack { .. })) {
            return; // only stacked windows can be detached
        }
        // `remove` pops it from the stack (collapsing a 2-stack to a leaf), keeping
        // `node_id` valid — it rewrites the node to a Leaf when one member remains.
        self.remove(win);
        if self.nodes.contains_key(&node_id) {
            self.split_leaf(node_id, win, Side::Right);
        } else {
            // The stack somehow emptied (shouldn't happen: a stack always has ≥2):
            // just re-insert the detached window.
            self.insert(win, None);
        }
    }

    /// Make `idx` the active (shown) tab of stack `node`. No-op for non-stacks or an
    /// out-of-range index.
    fn set_active(&mut self, node: NodeId, idx: usize) {
        if let Some(Node::Stack { wins, active }) = self.nodes.get_mut(&node) {
            if idx < wins.len() {
                *active = idx;
            }
        }
    }
}

/// Pure geometry: walk `tree` over `area`, emitting one rect per leaf. Each leaf
/// rect is the node's slice of its parent's span, inset by [`GAP`]. Recursive,
/// allocation-light, and entirely free of compositor state — the unit tests
/// exercise this directly.
fn layout_tree(
    tree: &Tree,
    area: Rectangle<i32, Logical>,
) -> Vec<(WinId, Rectangle<i32, Logical>)> {
    let mut out = Vec::with_capacity(tree.len());
    if let Some(root) = tree.root {
        // Outer margin: a FULL gap, so the space around the grid reads the same as
        // the space between tiles. Each leaf then takes another half-gap off its own
        // edges, and two neighbours contribute half each — so an interior gutter is
        // gap() wide and the outer margin is gap() too. (It used to inset by half,
        // which made the screen edge look half as loose as every gutter and left the
        // wallpaper barely visible around the grid.)
        layout_node(tree, root, inset(area, gap()), &mut out, 0);
    }
    out
}

/// Recursively lay out `id` into `area`, appending leaf rects to `out`.
/// Max tree depth walked before bailing — a broken (cyclic) tree must never hard-
/// freeze the compositor's single event-loop thread. Far above any real layout.
const MAX_TREE_DEPTH: u32 = 256;

fn layout_node(
    tree: &Tree,
    id: NodeId,
    area: Rectangle<i32, Logical>,
    out: &mut Vec<(WinId, Rectangle<i32, Logical>)>,
    depth: u32,
) {
    if depth > MAX_TREE_DEPTH {
        tracing::error!(
            id,
            "layout_node: tree too deep — cyclic/corrupt tree, bailing"
        );
        return;
    }
    match tree.nodes.get(&id) {
        Some(Node::Leaf { win }) => out.push((*win, area)),
        // All stacked windows occupy the same content rect (the tile below the tab
        // strip); the ACTIVE one is emitted LAST so it maps on top and covers the
        // rest (monocle-style — no unmap needed, so the Window handles survive and
        // retain_leaves still sees every member). The tab strip is drawn as chrome.
        Some(Node::Stack { wins, active }) => {
            let content = Rectangle::new(
                (area.loc.x, area.loc.y + TAB_BAR_H).into(),
                (area.size.w, (area.size.h - TAB_BAR_H).max(1)).into(),
            );
            for (i, &w) in wins.iter().enumerate() {
                if i != *active {
                    out.push((w, content));
                }
            }
            if let Some(&w) = wins.get(*active) {
                out.push((w, content));
            }
        }
        Some(Node::Split {
            orientation,
            children,
            sizes,
        }) => {
            let total: f32 = sizes.iter().sum();
            if total <= 0.0 || children.is_empty() {
                return;
            }
            let horizontal = *orientation == Orientation::Horizontal;
            let span = if horizontal { area.size.w } else { area.size.h };
            let start = if horizontal { area.loc.x } else { area.loc.y };

            // Distribute `span` across children by weight. Accumulate the
            // floating cursor and round each boundary, so the children exactly
            // tile the parent with no 1px gap/overlap from independent rounding
            // (the last child absorbs any remainder).
            let mut acc = 0.0_f32;
            let mut prev_edge = start;
            for (i, (&child, &w)) in children.iter().zip(sizes).enumerate() {
                acc += w;
                let edge = if i + 1 == children.len() {
                    start + span
                } else {
                    start + ((acc / total) * span as f32).round() as i32
                };
                let len = edge - prev_edge;
                let cell = if horizontal {
                    Rectangle::new(
                        Point::from((prev_edge, area.loc.y)),
                        Size::from((len.max(0), area.size.h.max(0))),
                    )
                } else {
                    Rectangle::new(
                        Point::from((area.loc.x, prev_edge)),
                        Size::from((area.size.w.max(0), len.max(0))),
                    )
                };
                // Inset interior boundaries by half a gap each so neighbours end
                // up gap() px apart (the shared edge contributes gap()/2 from each).
                layout_node(
                    tree,
                    child,
                    gap_cell(cell, i, children.len(), horizontal),
                    out,
                    depth + 1,
                );
                prev_edge = edge;
            }
        }
        None => {}
    }
}

/// Inset a rect uniformly by `by` px on all sides (clamped to non-negative size).
fn inset(rect: Rectangle<i32, Logical>, by: i32) -> Rectangle<i32, Logical> {
    let w = (rect.size.w - 2 * by).max(0);
    let h = (rect.size.h - 2 * by).max(0);
    Rectangle::new(
        Point::from((rect.loc.x + by, rect.loc.y + by)),
        Size::from((w, h)),
    )
}

/// Inset a child cell's *interior* edges by `GAP / 2` so adjacent siblings end up
/// `GAP` px apart. The first/last child along the split axis keep their outer
/// edge flush (the outer margin is already applied once at the root in
/// [`layout_tree`]); only shared boundaries are gapped.
fn gap_cell(
    cell: Rectangle<i32, Logical>,
    idx: usize,
    count: usize,
    horizontal: bool,
) -> Rectangle<i32, Logical> {
    let half = gap() / 2;
    let (mut loc, mut size) = (cell.loc, cell.size);
    if horizontal {
        if idx > 0 {
            loc.x += half;
            size.w -= half;
        }
        if idx + 1 < count {
            size.w -= half;
        }
    } else {
        if idx > 0 {
            loc.y += half;
            size.h -= half;
        }
        if idx + 1 < count {
            size.h -= half;
        }
    }
    size.w = size.w.max(0);
    size.h = size.h.max(0);
    Rectangle::new(loc, size)
}

// ---- Dynamic (non-BSP) strategies: pure `(area, ordered ids) -> rects` ----
// These return ungapped rects that exactly tile `area`; `compute` applies the gap()
// as a uniform half-inset per tile. Each is directly unit-testable.

/// "All in a row": `n` equal cells along the work area's WIDER axis (columns on a
/// landscape output, rows on a portrait one). The last cell absorbs the rounding
/// remainder so the area is exactly covered.
fn rows(area: Rectangle<i32, Logical>, ids: &[WinId]) -> Vec<(WinId, Rectangle<i32, Logical>)> {
    let n = ids.len();
    let horizontal = area.size.w >= area.size.h;
    let span = if horizontal { area.size.w } else { area.size.h } as i64;
    let start = if horizontal { area.loc.x } else { area.loc.y };
    let mut out = Vec::with_capacity(n);
    let mut prev = start;
    for (i, &id) in ids.iter().enumerate() {
        let edge = if i + 1 == n {
            start + span as i32
        } else {
            start + (((i as i64 + 1) * span) / n as i64) as i32
        };
        let len = edge - prev;
        let rect = if horizontal {
            Rectangle::new(
                Point::from((prev, area.loc.y)),
                Size::from((len.max(0), area.size.h.max(0))),
            )
        } else {
            Rectangle::new(
                Point::from((area.loc.x, prev)),
                Size::from((area.size.w.max(0), len.max(0))),
            )
        };
        out.push((id, rect));
        prev = edge;
    }
    out
}

/// "All in a stack" / monocle: every window fills the whole work area. Only the
/// topmost (last-mapped) is visible; switching between them is a future keybind.
fn monocle(area: Rectangle<i32, Logical>, ids: &[WinId]) -> Vec<(WinId, Rectangle<i32, Logical>)> {
    ids.iter().map(|&id| (id, area)).collect()
}

/// Fibonacci spiral / dwindle (a direct port of dwm's `fibonacci(s)`; `dwindle`
/// = the `s == 1` case cascading to a corner, spiral = `s == 0` winding around the
/// centre). Each window bisects the remaining region, alternating split axis; the
/// first keeps `mfact` of the width.
fn fib(
    area: Rectangle<i32, Logical>,
    ids: &[WinId],
    mfact: f32,
    dwindle: bool,
) -> Vec<(WinId, Rectangle<i32, Logical>)> {
    let n = ids.len();
    let mut out = Vec::with_capacity(n);
    let s = dwindle; // dwm: s == 1 -> dwindle, s == 0 -> spiral
    let ww = area.size.w;
    let wy = area.loc.y;
    let (mut nx, mut ny, mut nw, mut nh) = (area.loc.x, area.loc.y, area.size.w, area.size.h);
    for (i, &id) in ids.iter().enumerate() {
        if i < n - 1 {
            if i % 2 == 1 {
                nh /= 2;
            } else {
                nw /= 2;
            }
            if i % 4 == 2 && !s {
                nx += nw;
            } else if i % 4 == 3 && !s {
                ny += nh;
            }
        }
        match i % 4 {
            0 => {
                if s {
                    ny += nh;
                } else {
                    ny -= nh;
                }
            }
            1 => nx += nw,
            2 => ny += nh,
            3 => {
                if s {
                    nx += nw;
                } else {
                    nx -= nw;
                }
            }
            _ => unreachable!(),
        }
        if i == 0 {
            if n != 1 {
                nw = (ww as f32 * mfact) as i32;
            }
            ny = wy;
        } else if i == 1 {
            nw = ww - nw;
        }
        out.push((
            id,
            Rectangle::new(Point::from((nx, ny)), Size::from((nw.max(1), nh.max(1)))),
        ));
    }
    out
}

/// 5-zone classification of `p` within tile `rect`: an `EDGE`-wide band on each
/// side means "split the leaf there"; the middle means "swap". Returns the
/// [`DropZone`] and the half/whole-rect preview the overlay highlights.
fn classify_zone(
    leaf: NodeId,
    rect: Rectangle<i32, Logical>,
    p: Point<i32, Logical>,
) -> (DropZone, Rectangle<i32, Logical>) {
    const EDGE: f32 = 0.25;
    let fx = (p.x - rect.loc.x) as f32 / rect.size.w.max(1) as f32;
    let fy = (p.y - rect.loc.y) as f32 / rect.size.h.max(1) as f32;
    let (dl, dr, dt, db) = (fx, 1.0 - fx, fy, 1.0 - fy);
    let nearest = dl.min(dr).min(dt).min(db);
    let half_w = rect.size.w / 2;
    let half_h = rect.size.h / 2;
    if nearest >= EDGE {
        (DropZone::Swap { leaf }, rect)
    } else if nearest == dl {
        let preview = Rectangle::new(rect.loc, Size::from((half_w, rect.size.h)));
        (
            DropZone::SplitLeaf {
                leaf,
                side: Side::Left,
            },
            preview,
        )
    } else if nearest == dr {
        let preview = Rectangle::new(
            Point::from((rect.loc.x + rect.size.w - half_w, rect.loc.y)),
            Size::from((half_w, rect.size.h)),
        );
        (
            DropZone::SplitLeaf {
                leaf,
                side: Side::Right,
            },
            preview,
        )
    } else if nearest == dt {
        let preview = Rectangle::new(rect.loc, Size::from((rect.size.w, half_h)));
        (
            DropZone::SplitLeaf {
                leaf,
                side: Side::Top,
            },
            preview,
        )
    } else {
        let preview = Rectangle::new(
            Point::from((rect.loc.x, rect.loc.y + rect.size.h - half_h)),
            Size::from((rect.size.w, half_h)),
        );
        (
            DropZone::SplitLeaf {
                leaf,
                side: Side::Bottom,
            },
            preview,
        )
    }
}

/// Engine-authoritative tiling layout. Owns the [`Tree`] and a per-window
/// configure cache; the `Space` is downstream of both.
#[derive(Default)]
pub struct Tiled {
    tree: Tree,
    /// Last geometry we configured each window to, keyed by [`WinId`]. The
    /// configure-diff cache: [`arrange`](Tiled::arrange) only re-`configure`s a
    /// window whose target rect differs from this, preventing configure storms.
    configured: HashMap<WinId, Rectangle<i32, Logical>>,
    /// Most-recently-mapped window, used as the split anchor for the next
    /// `map_new` ("split the focused/last leaf").
    last_focus: Option<WinId>,
    /// How the window set is turned into rects. `Bsp` uses the editable `tree`;
    /// the others compute purely from the ordered leaf list (fixed ratios).
    strategy: TilingStrategy,
    /// Gutter hit-rects from the last [`arrange`](Tiled::arrange). Only the `Bsp`
    /// strategy produces these (the others have no draggable boundaries).
    gutters: Vec<Gutter>,
    /// Stack tab strips from the last [`arrange`](Tiled::arrange) (drawn + clicked).
    tabs: Vec<TabBar>,
}

impl Tiled {
    /// A fresh, empty BSP tiled layout.
    pub fn new() -> Self {
        Self::default()
    }

    /// A fresh, empty layout using `strategy`.
    pub fn with_strategy(strategy: TilingStrategy) -> Self {
        Self {
            strategy,
            ..Self::default()
        }
    }

    /// Re-absorb the windows described by `snap` as tiled leaves (BSP), in snapshot
    /// order. Used by [`build`](super::build) when a workspace is switched *to*
    /// Tiled so existing windows are tiled rather than dropped.
    pub fn from_snapshot(snap: &LayoutSnapshot) -> Self {
        Self::from_snapshot_with(snap, TilingStrategy::Bsp)
    }

    /// Like [`from_snapshot`](Self::from_snapshot) but selecting `strategy`. The
    /// `tree` is still built the same way (it holds the ordered window set); the
    /// non-BSP strategies just read its leaf list instead of its split structure.
    pub fn from_snapshot_with(snap: &LayoutSnapshot, strategy: TilingStrategy) -> Self {
        let mut t = Self::with_strategy(strategy);
        for (id, _geo, _placement) in &snap.items {
            t.tree.insert(*id, t.last_focus);
            t.last_focus = Some(*id);
        }
        t
    }

    /// Pure geometry pass: the rect every managed window should occupy in `area`.
    /// `arrange` applies this to the `Space`; the tests assert on it directly.
    fn compute(&self, area: Rectangle<i32, Logical>) -> Vec<(WinId, Rectangle<i32, Logical>)> {
        // BSP reads the editable tree (and applies the gap as it recurses); the
        // dynamic strategies tile the ordered leaf list and get the gap applied as
        // a uniform half-inset per tile afterwards.
        if self.strategy == TilingStrategy::Bsp {
            return layout_tree(&self.tree, area);
        }
        let ids = self.tree.collect_leaves();
        if ids.is_empty() {
            return Vec::new();
        }
        // Outer margin, so the wallpaper shows around the grid and the screen edge
        // reads the same as the gutters inside it (see `layout_tree`): half here,
        // half again per tile below. MONOCLE is deliberately excluded — its contract
        // is that every window fills the work area exactly (Macroscope High), which
        // is also what a user picking "one window at a time" is asking for.
        let outer = inset(area, gap() / 2);
        let raw = match self.strategy {
            TilingStrategy::Rows => rows(outer, &ids),
            TilingStrategy::Monocle => monocle(area, &ids),
            TilingStrategy::Spiral => fib(outer, &ids, MFACT, false),
            TilingStrategy::Dwindle => fib(outer, &ids, MFACT, true),
            TilingStrategy::Bsp => unreachable!("handled above"),
        };
        // Monocle stacks windows that each fill the WHOLE work area — no inter-tile
        // gap applies (they don't sit beside each other), so return them as-is.
        if self.strategy == TilingStrategy::Monocle {
            return raw;
        }
        raw.into_iter()
            .map(|(id, r)| {
                // Gap each tile, but never drop one: on a degenerate (overcrowded)
                // output a 0-px tile is clamped to 1px so the window still gets new
                // geometry rather than going stale at an old position.
                let r = inset(r, gap() / 2);
                let size = Size::from((r.size.w.max(1), r.size.h.max(1)));
                (id, Rectangle::new(r.loc, size))
            })
            .collect()
    }

    /// Classify a drag drop at `pos` into a [`DropZone`] plus the rect an overlay
    /// should preview. Pure (reads the computed tile rects). Only the editable BSP
    /// strategy has a tree to drop into; the fixed-ratio strategies return `None`
    /// (a drag there just snaps back on release).
    fn classify_drop(
        &self,
        area: Rectangle<i32, Logical>,
        pos: Point<f64, Logical>,
    ) -> Option<(DropZone, Rectangle<i32, Logical>)> {
        if self.strategy != TilingStrategy::Bsp {
            return None;
        }
        let p = pos.to_i32_round();
        let computed = self.compute(area);
        if computed.is_empty() {
            // Only a release INSIDE the empty workspace seeds it; a drop outside the
            // work area is ignored (snap back), not captured.
            return area.contains(p).then_some((DropZone::IntoEmpty, area));
        }
        let (win, rect) = computed.iter().find(|(_, r)| r.contains(p))?;
        let leaf = *self.tree.leaves.get(win)?;
        Some(classify_zone(leaf, *rect, p))
    }

    /// Apply a resolved [`DropZone`] for the `dragged` window to the tree (the next
    /// `arrange` reflows). Dropping onto the dragged window's own tile, or onto an
    /// `IntoEmpty`/`Float` zone in pure tiling, is a no-op — the window snaps back.
    fn apply_drop(&mut self, dragged: WinId, zone: DropZone) {
        match zone {
            DropZone::SplitLeaf { leaf, side } => {
                if self.tree.win_of(leaf) != Some(dragged) {
                    self.tree.relocate(dragged, leaf, side);
                }
            }
            DropZone::Swap { leaf } => {
                // Centre drop = stack the dragged window onto the target's tile
                // (COSMIC behaviour). stack_onto no-ops on a non-terminal target or
                // the dragged window's own tile.
                self.tree.stack_onto(leaf, dragged);
            }
            DropZone::IntoEmpty => {
                // Drop into an empty tiled workspace: insert as the first leaf. (If
                // the dragged window is already managed — a same-workspace drag,
                // where the tree can't be empty — this is a no-op snap-back.)
                if !self.tree.leaves.contains_key(&dragged) {
                    self.tree.insert(dragged, None);
                }
            }
            // Float-out belongs to Mixed mode; in pure tiling it snaps back.
            DropZone::Float => {}
            // Smeary zones never reach a BSP tree.
            DropZone::NewLane { .. } | DropZone::InLane { .. } => {}
        }
    }

    /// Gutter hit-rects for the current strategy: only BSP has draggable split
    /// boundaries; the dynamic strategies are fixed-ratio, so they have none.
    fn recompute_gutters(&self, area: Rectangle<i32, Logical>) -> Vec<Gutter> {
        if self.strategy == TilingStrategy::Bsp {
            gutters_for(&self.tree, area)
        } else {
            Vec::new()
        }
    }

    /// Tab strips for every stack, derived from the computed layout: a stack's tab
    /// strip sits in the `TAB_BAR_H` band directly above its (shared) content rect,
    /// split into equal segments. Only BSP has stacks. Pure.
    fn recompute_tabs(&self, area: Rectangle<i32, Logical>) -> Vec<TabBar> {
        if self.strategy != TilingStrategy::Bsp {
            return Vec::new();
        }
        let rect_of: HashMap<WinId, Rectangle<i32, Logical>> =
            layout_tree(&self.tree, area).into_iter().collect();
        let mut out = Vec::new();
        for (&node, n) in &self.tree.nodes {
            let Node::Stack { wins, active } = n else {
                continue;
            };
            // Any member's content rect locates the strip (they all share it).
            let Some(content) = wins.iter().find_map(|w| rect_of.get(w).copied()) else {
                continue;
            };
            let strip_x = content.loc.x;
            let strip_y = content.loc.y - TAB_BAR_H;
            let width = content.size.w;
            let count = wins.len() as i32;
            let mut tabs = Vec::with_capacity(wins.len());
            let mut prev = strip_x;
            for (i, &win) in wins.iter().enumerate() {
                let edge = if i + 1 == wins.len() {
                    strip_x + width
                } else {
                    strip_x + ((i as i32 + 1) * width) / count
                };
                tabs.push(TabSegment {
                    rect: Rectangle::new(
                        (prev, strip_y).into(),
                        ((edge - prev).max(0), TAB_BAR_H).into(),
                    ),
                    win,
                    active: i == *active,
                });
                prev = edge;
            }
            out.push(TabBar { node, tabs });
        }
        out
    }

    /// The gutter under `pos` (its hit-rect grown by `slop` px), if any — the
    /// boundary a press at `pos` would start resizing. Reads the gutters from the
    /// last [`arrange`](Tiled::arrange). The interactive grab that turns this into a
    /// live drag is the remaining (input-driven) half of Phase 3.
    pub fn gutter_under(&self, pos: Point<f64, Logical>, slop: i32) -> Option<Gutter> {
        let p = pos.to_i32_round();
        // With narrow nested tiles, slop-expanded gutters can overlap; pick the
        // NEAREST gutter (perpendicular distance to its centre line) rather than the
        // first in the list, so a click resolves to the closest boundary.
        self.gutters
            .iter()
            .filter(|g| inset(g.rect, -slop).contains(p))
            .min_by_key(|g| match g.axis {
                Orientation::Horizontal => (p.x - (g.rect.loc.x + g.rect.size.w / 2)).abs(),
                Orientation::Vertical => (p.y - (g.rect.loc.y + g.rect.size.h / 2)).abs(),
            })
            .copied()
    }

    /// Pure configure-diff: of the freshly `compute`d rects, return only those
    /// that changed vs the cache, and update the cache to match. The returned set
    /// is exactly the windows that must be re-`configure`d this `arrange`.
    fn diff(
        &mut self,
        computed: &[(WinId, Rectangle<i32, Logical>)],
    ) -> Vec<(WinId, Rectangle<i32, Logical>)> {
        let mut changed = Vec::new();
        for &(id, geo) in computed {
            if self.configured.get(&id) != Some(&geo) {
                self.configured.insert(id, geo);
                changed.push((id, geo));
            }
        }
        // Drop cache entries for windows no longer in the tree, so a WinId reused
        // for a future window can't match a stale rect.
        let live: std::collections::HashSet<WinId> = computed.iter().map(|&(id, _)| id).collect();
        self.configured.retain(|id, _| live.contains(id));
        changed
    }
}

impl Layout for Tiled {
    fn name(&self) -> &'static str {
        "tiled"
    }

    fn map_new(&mut self, space: &mut Space<Window>, area: LayoutArea, window: Window) {
        let Some(id) = window_state(&window).map(|s| s.id) else {
            // No WinId minted: fall back to a plain placement so the window is at
            // least mapped (should not happen — new_toplevel always mints first).
            space.map_element(window, area.rect.loc, false);
            return;
        };

        let node = self.tree.insert(id, self.last_focus);
        self.last_focus = Some(id);
        set_placement(&window, Placement::Tiled(node));

        // Map first so the window is in the Space; arrange() then reconciles every
        // tile's geometry (including this one) and configures the changed ones.
        space.map_element(window, area.rect.loc, true);
        self.arrange(space, area);
    }

    fn forget(&mut self, window: &Window) {
        if let Some(id) = window_state(window).map(|s| s.id) {
            self.tree.remove(id);
            self.configured.remove(&id);
            if self.last_focus == Some(id) {
                self.last_focus = None;
            }
        }
        // The caller still owns Space::unmap_elem (see TheCore::remove_window);
        // the surviving tiles are reflowed by the arrange that follows.
    }

    fn arrange(&mut self, space: &mut Space<Window>, area: LayoutArea) {
        // Drop any leaves whose window is no longer mapped before laying out, so a
        // window that vanished without forget() can't keep reserving a tile.
        let live: HashSet<WinId> = space
            .elements()
            .filter_map(|w| Some(window_state(w)?.id))
            .collect();
        self.tree.retain_leaves(&live);

        let computed = self.compute(area.rect);

        // Recompute gutter chrome. Only BSP has draggable boundaries; the dynamic
        // strategies are fixed-ratio, so they expose no gutters (a press there
        // falls through to focus, not resize).
        self.gutters = self.recompute_gutters(area.rect);
        self.tabs = self.recompute_tabs(area.rect);

        // Resolve WinId -> Window once up front (Space is the source of truth for
        // what's actually mapped; a leaf with no live window is simply skipped).
        let by_id: HashMap<WinId, Window> = space
            .elements()
            .filter_map(|w| Some((window_state(w)?.id, w.clone())))
            .collect();

        // Stack members under the active tab are fully covered by it (same rect,
        // mapped below): mark them so the render loops stop sending them frame
        // callbacks — a hidden tab otherwise keeps rendering at full rate. Every
        // window on this screen is set explicitly, true or false, each arrange.
        // ... but only under an active tab that is actually opaque. A translucent
        // active window (a terminal at 90 %) shows the tabs behind it, and a member
        // whose frame callbacks stop would freeze in that see-through (review).
        // What the client declared opaque decides; no declaration means not opaque.
        let covered: HashSet<WinId> = self
            .tree
            .nodes
            .values()
            .filter_map(|node| match node {
                Node::Stack { wins, active } => {
                    let opaque = wins
                        .get(*active)
                        .and_then(|id| by_id.get(id))
                        .is_some_and(crate::layout::window_is_opaque);
                    opaque.then(|| {
                        wins.iter()
                            .enumerate()
                            .filter(|(i, _)| i != active)
                            .map(|(_, w)| *w)
                            .collect::<Vec<_>>()
                    })
                }
                _ => None,
            })
            .flatten()
            .collect();
        for (id, window) in &by_id {
            // Only THIS tree's windows: by_id holds every mapped window, and an
            // arrange of one screen must not uncover another screen's stacks.
            if self.tree.leaves.contains_key(id) {
                crate::layout::set_covered(window, covered.contains(id));
            }
        }

        // In a tree with company, TILING WINS over maximise.
        //
        // A maximised window is skipped further down so an unrelated reflow cannot yank
        // it to tile size behind the client's back. That is right for the only window on
        // a screen and wrong the moment a second one arrives: the maximised one covers
        // the whole screen while its neighbour gets half, and no amount of tiling will
        // split them (report: "I know nautilus can be half my screen, why can't it be
        // now"). With something to share with, drop the maximised state and let it take
        // its tile like everything else.
        //
        // Done BEFORE diff(), over EVERY tile rather than the changed ones. `configured`
        // records the tile a window would occupy even while it is skipped for being
        // maximised, so by the second arrange its tile already counts as unchanged;
        // deciding this after the filter would leave it maximised over its neighbour
        // forever. Clearing `configured` is what makes the tile get sent: the window is
        // leaving a geometry the layout never chose, so "unchanged since last arrange"
        // is not true of what is on screen.
        if computed.len() > 1 {
            for (id, _) in &computed {
                let Some(window) = by_id.get(id) else {
                    continue;
                };
                if crate::layout::premaximize_geometry(window).is_none() {
                    continue;
                }
                crate::layout::set_premaximize_geometry(window, None);
                if let Some(toplevel) = window.toplevel() {
                    toplevel.with_pending_state(|state| {
                        state.states.unset(
                            smithay::reexports::wayland_protocols::xdg::shell::server::
                                xdg_toplevel::State::Maximized,
                        );
                    });
                }
                self.configured.remove(id);
            }
        }

        let changed = self.diff(&computed);
        if !changed.is_empty() {
            // debug, not info: a gutter drag arranges once per frame, and the
            // default subscriber (no RUST_LOG) prints INFO — this was a line with
            // a Debug-formatted Vec of rects at pointer rate.
            tracing::debug!(
                tiles = computed.len(),
                reconfigured = changed.len(),
                rects = ?changed,
                "tiled arrange"
            );
        }
        let changed_ids: HashSet<WinId> = changed.iter().map(|&(id, _)| id).collect();

        // Only re-map + configure the tiles whose geometry actually CHANGED.
        // Re-mapping an unchanged window is not free: Smithay's `map_element`
        // removes and re-inserts the element at the top of the stack, so mapping
        // every tile every arrange would rewrite z-order to traversal order and
        // make `space.elements().last()` (used for focus) wrong. Skipping the
        // no-op map keeps z-order — and is also the configure-storm guard.
        for (id, geo) in computed {
            if !changed_ids.contains(&id) {
                // Unchanged tile: no re-map (z-order) and no size — but its tiled
                // states are re-asserted, a no-op configure unless something shed
                // them (a floating screen's sweep while the window was in transit
                // between screens). Tiles wear them, floats do not, on every arrange
                // from both sides.
                if let Some(toplevel) = by_id.get(&id).and_then(|w| w.toplevel()) {
                    toplevel.with_pending_state(|state| crate::layout::set_tiled_states(state, true));
                    toplevel.send_pending_configure();
                }
                continue;
            }
            let Some(window) = by_id.get(&id) else {
                continue;
            };
            // A MAXIMISED window alone on its screen keeps its own geometry: nothing
            // is waiting for the space, and yanking it down to tile size while the
            // client still believes it is maximised only produces a confused window.
            // With other tiles present it has to yield — see `sharing` above.
            // Still maximised at this point means it is ALONE on this screen (the pass
            // above un-maximises anything that has to share): nothing is waiting for the
            // space, so leave it filling the screen rather than yanking it to tile size
            // while the client still believes it is maximised.
            if crate::layout::premaximize_geometry(window).is_some() {
                // …but maximised for THIS screen. A maximised window dragged from a
                // larger monitor arrives still sized for the one it left and overflows
                // (report: Zen would not shrink onto the smaller top screen); re-issue
                // the maximise for this work area rather than leave it be.
                let want = area.rect;
                let have = Rectangle::new(
                    space.element_location(window).unwrap_or_default(),
                    window.geometry().size,
                );
                if have != want {
                    space.map_element(window.clone(), want.loc, false);
                    if let Some(toplevel) = window.toplevel() {
                        toplevel.with_pending_state(|state| {
                            state.size = Some(want.size);
                            crate::layout::set_tiled_states(state, true);
                        });
                        toplevel.send_pending_configure();
                    }
                }
                continue;
            }
            space.map_element(window.clone(), geo.loc, false);
            if let Some(toplevel) = window.toplevel() {
                toplevel.with_pending_state(|state| {
                    state.size = Some(geo.size);
                    crate::layout::set_tiled_states(state, true);
                });
                toplevel.send_pending_configure();
            }
        }
    }

    fn gutter_axis_at(&self, pos: Point<f64, Logical>, slop: i32) -> Option<Orientation> {
        self.gutter_under(pos, slop).map(|g| g.axis)
    }

    fn tracks(&self, win: WinId) -> bool {
        self.tree.leaves.contains_key(&win)
    }

    fn replace_window(
        &mut self,
        _space: &mut Space<Window>,
        _area: LayoutArea,
        old: &Window,
        new: &Window,
    ) -> bool {
        let (Some(o), Some(n)) = (
            window_state(old).map(|s| s.id),
            window_state(new).map(|s| s.id),
        ) else {
            return false;
        };
        // Drop any tile the new window got on its own before looking the old one
        // up: removing a leaf can collapse a split around it.
        self.tree.remove(n);
        let Some(&leaf) = self.tree.leaves.get(&o) else {
            return false;
        };
        match self.tree.nodes.get_mut(&leaf) {
            Some(Node::Leaf { win }) => *win = n,
            Some(Node::Stack { wins, active }) => {
                // The newcomer takes the old member's tab and becomes the active
                // one: the caller raises and focuses it, and the stack's own idea
                // of who is on top must agree. Every member is re-configured, so
                // the arrange pass restacks them active-last.
                let Some(i) = wins.iter().position(|w| *w == o) else {
                    return false;
                };
                wins[i] = n;
                *active = i;
                for w in wins.iter() {
                    self.configured.remove(w);
                }
            }
            _ => return false,
        }
        self.tree.leaves.remove(&o);
        self.tree.leaves.insert(n, leaf);
        self.configured.remove(&o);
        self.configured.remove(&n);
        if self.last_focus == Some(o) {
            self.last_focus = Some(n);
        }
        set_placement(new, Placement::Tiled(leaf));
        true
    }

    fn gutters(&self) -> &[Gutter] {
        &self.gutters
    }

    fn tab_bars(&self) -> &[TabBar] {
        &self.tabs
    }

    fn tiles(&self) -> Vec<(WinId, Rectangle<i32, Logical>)> {
        // The configure cache IS the per-window tile rect, but it includes INACTIVE
        // stack members (all configured to the shared content rect). Only the visible
        // window of each node can be seen to overflow, so restrict to those: a leaf's
        // window, or a stack's active member.
        let visible: HashSet<WinId> = self
            .tree
            .nodes
            .values()
            .filter_map(|n| match n {
                Node::Leaf { win } => Some(*win),
                Node::Stack { wins, active } => wins.get(*active).copied(),
                _ => None,
            })
            .collect();
        self.configured
            .iter()
            .filter(|(id, _)| visible.contains(id))
            .map(|(&id, &rect)| (id, rect))
            .collect()
    }

    fn click_tab(&mut self, pos: Point<f64, Logical>) -> Option<WinId> {
        let p: Point<i32, Logical> = pos.to_i32_round();
        // Find the stack whose tab strip the cursor is in, then pick a segment by x.
        // We hit-test the whole contiguous strip band (not each segment's half-open
        // rect) and clamp to the nearest segment, so a near-miss at a segment boundary
        // or the strip's right edge still switches tabs instead of falling through to
        // input's "clicked empty space → deactivate everything" path.
        let (node, idx, win) = self.tabs.iter().find_map(|bar| {
            let first = bar.tabs.first()?;
            let last = bar.tabs.last()?;
            let y0 = first.rect.loc.y;
            let x0 = first.rect.loc.x;
            let x1 = last.rect.loc.x + last.rect.size.w;
            if p.y < y0 || p.y >= y0 + TAB_BAR_H || p.x < x0 || p.x >= x1 {
                return None;
            }
            // Segments are contiguous along x: the last one starting at or before p.x.
            let idx = bar
                .tabs
                .iter()
                .rposition(|t| p.x >= t.rect.loc.x)
                .unwrap_or(0);
            Some((bar.node, idx, bar.tabs[idx].win))
        })?;
        self.tree.set_active(node, idx);
        // The activated tab is now the focused leaf: the next `map_new` should
        // split beside it, not beside whatever was remembered before the click.
        self.last_focus = Some(win);
        Some(win)
    }

    fn tab_detach(&mut self, pos: Point<f64, Logical>) -> Option<WinId> {
        let p: Point<i32, Logical> = pos.to_i32_round();
        // The button rect comes from the shared `tab_detach_button` so the hit target
        // exactly matches what the renderer draws (no invisible hitbox).
        let win = self.tabs.iter().find_map(|bar| {
            bar.tabs.iter().find_map(|t| {
                super::tab_detach_button(t.rect)
                    .filter(|btn| btn.contains(p))
                    .map(|_| t.win)
            })
        })?;
        self.tree.detach(win);
        // The detached window is now its own tile: focus follows it.
        self.last_focus = Some(win);
        Some(win)
    }

    fn pointer_action(
        &mut self,
        space: &Space<Window>,
        _area: LayoutArea,
        pos: Point<f64, Logical>,
    ) -> PointerAction {
        // A press on a gutter starts a split-resize; the caller turns this into a
        // GutterResizeGrab. Otherwise fall through to its raise + focus behaviour
        // (tear-out is Phase 4).
        let _ = space.element_under(pos);
        match self.gutter_under(pos, GUTTER_GRAB_SLOP) {
            Some(gutter) => PointerAction::ResizeGutter { gutter },
            None => PointerAction::None,
        }
    }

    fn drop_target(
        &self,
        _space: &Space<Window>,
        area: LayoutArea,
        pos: Point<f64, Logical>,
    ) -> Option<(DropZone, Rectangle<i32, Logical>)> {
        self.classify_drop(area.rect, pos)
    }

    fn drag_end(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        window: &Window,
        pos: Point<f64, Logical>,
    ) {
        let Some(dragged) = window_state(window).map(|s| s.id) else {
            return;
        };
        if let Some((zone, _preview)) = self.classify_drop(area.rect, pos) {
            self.apply_drop(dragged, zone);
            // relocate mints a new leaf and swap exchanges WinIds between leaves, so
            // the windows' stored Placement::Tiled(leaf) ids would be stale — re-sync
            // each managed window to the leaf it now occupies.
            for window in space.elements() {
                if let Some(id) = window_state(window).map(|s| s.id) {
                    if let Some(&leaf) = self.tree.leaves.get(&id) {
                        set_placement(window, Placement::Tiled(leaf));
                    }
                }
            }
        }
        // No zone (or unmanaged window) → nothing changes; the caller's `arrange`
        // snaps the window back to its tile.
    }

    fn resize_gutter(&mut self, gutter: &Gutter, delta_fraction: f32) {
        // Shift the split ratio at this gutter's boundary; the next arrange reflows.
        // The pointer grab that drives this (turning a pixel drag into
        // delta_fraction = drag_px / gutter.span) lands with the interactive part
        // of Phase 3.
        self.tree
            .resize_boundary(gutter.node, gutter.boundary, delta_fraction);
    }

    fn allows_floating(&self) -> bool {
        // Pure Tiled tiles everything.
        false
    }

    fn snapshot(&self, space: &Space<Window>) -> LayoutSnapshot {
        // Emit one item per tiled leaf, in tree order, with its current Space
        // geometry so a switch away from Tiled can restore positions.
        let mut items = Vec::with_capacity(self.tree.len());
        if let Some(root) = self.tree.root {
            collect_leaves(&self.tree, root, &mut items, space, 0);
        }
        LayoutSnapshot { items }
    }
}

/// In-order leaf walk feeding [`Tiled::snapshot`].
fn collect_leaves(
    tree: &Tree,
    id: NodeId,
    items: &mut Vec<(WinId, Rectangle<i32, Logical>, Placement)>,
    space: &Space<Window>,
    depth: u32,
) {
    if depth > MAX_TREE_DEPTH {
        tracing::error!(
            id,
            "collect_leaves(snapshot): tree too deep — cyclic/corrupt, bailing"
        );
        return;
    }
    let geo_of = |win: WinId| {
        space
            .elements()
            .find(|w| window_state(w).is_some_and(|s| s.id == win))
            .map(|w| {
                Rectangle::new(
                    space.element_location(w).unwrap_or_default(),
                    w.geometry().size,
                )
            })
            .unwrap_or_default()
    };
    match tree.nodes.get(&id) {
        Some(Node::Leaf { win }) => {
            items.push((*win, geo_of(*win), Placement::Tiled(id)));
        }
        // Emit EVERY stacked window (hidden ones too) so a mode switch keeps them;
        // inactive ones aren't mapped, so their geo falls back to default.
        Some(Node::Stack { wins, .. }) => {
            for &win in wins {
                items.push((win, geo_of(win), Placement::Tiled(id)));
            }
        }
        Some(Node::Split { children, .. }) => {
            for &c in children {
                collect_leaves(tree, c, items, space, depth + 1);
            }
        }
        None => {}
    }
}

/// Build gutter hit-rects (the draggable strips between siblings) for the current
/// tree. Inert in Phase 2 — returned for completeness so Phase 3 can hit-test
/// them without changing the trait.
fn gutters_for(tree: &Tree, area: Rectangle<i32, Logical>) -> Vec<Gutter> {
    let mut out = Vec::new();
    if let Some(root) = tree.root {
        // Same outer inset as `layout_tree` — a gutter strip that does not line up
        // with the tiles it sits between cannot be grabbed.
        gutters_node(tree, root, inset(area, gap()), &mut out, 0);
    }
    out
}

fn gutters_node(
    tree: &Tree,
    id: NodeId,
    area: Rectangle<i32, Logical>,
    out: &mut Vec<Gutter>,
    depth: u32,
) {
    if depth > MAX_TREE_DEPTH {
        tracing::error!(
            id,
            "gutters_node: tree too deep — cyclic/corrupt tree, bailing"
        );
        return;
    }
    let Some(Node::Split {
        orientation,
        children,
        sizes,
    }) = tree.nodes.get(&id)
    else {
        return;
    };
    let total: f32 = sizes.iter().sum();
    if total <= 0.0 || children.is_empty() {
        return;
    }
    let horizontal = *orientation == Orientation::Horizontal;
    let span = if horizontal { area.size.w } else { area.size.h };
    let start = if horizontal { area.loc.x } else { area.loc.y };

    let mut acc = 0.0_f32;
    let mut prev_edge = start;
    for (i, (&child, &w)) in children.iter().zip(sizes).enumerate() {
        acc += w;
        let edge = if i + 1 == children.len() {
            start + span
        } else {
            start + ((acc / total) * span as f32).round() as i32
        };
        let len = edge - prev_edge;
        let cell = if horizontal {
            Rectangle::new(
                Point::from((prev_edge, area.loc.y)),
                Size::from((len.max(0), area.size.h.max(0))),
            )
        } else {
            Rectangle::new(
                Point::from((area.loc.x, prev_edge)),
                Size::from((area.size.w.max(0), len.max(0))),
            )
        };
        // The strip between this child and the next.
        // `span` is the divisor when a grab turns a pixel drag into a fraction, so
        // never emit a gutter for a degenerate (<= 0) span.
        if i + 1 < children.len() && span > 0 {
            let g = if horizontal {
                Rectangle::new(
                    Point::from((edge - gap() / 2, area.loc.y)),
                    Size::from((gap(), area.size.h)),
                )
            } else {
                Rectangle::new(
                    Point::from((area.loc.x, edge - gap() / 2)),
                    Size::from((area.size.w, gap())),
                )
            };
            out.push(Gutter {
                rect: g,
                axis: *orientation,
                node: id,
                boundary: i,
                span,
            });
        }
        gutters_node(
            tree,
            child,
            gap_cell(cell, i, children.len(), horizontal),
            out,
            depth + 1,
        );
        prev_edge = edge;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new(Point::from((0, 0)), Size::from((w, h)))
    }

    /// Build a Tiled with `n` windows inserted in order (WinIds 1..=n), each
    /// splitting beside the previous — the exact sequence `map_new` produces.
    fn tiled_with(n: u64) -> Tiled {
        let mut t = Tiled::new();
        for id in 1..=n {
            t.tree.insert(id, t.last_focus);
            t.last_focus = Some(id);
        }
        t
    }

    /// Total pixel area covered by a set of rects (no double-counting assumed;
    /// paired with the no-overlap check below).
    fn covered(rects: &[(WinId, Rectangle<i32, Logical>)]) -> i64 {
        rects
            .iter()
            .map(|(_, r)| r.size.w as i64 * r.size.h as i64)
            .sum()
    }

    fn overlaps_any(rects: &[(WinId, Rectangle<i32, Logical>)]) -> bool {
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                if rects[i]
                    .1
                    .intersection(rects[j].1)
                    .is_some_and(|x| x.size.w > 0 && x.size.h > 0)
                {
                    return true;
                }
            }
        }
        false
    }

    #[test]
    fn insert_without_focus_does_not_steal_half() {
        // Two windows -> root is a Split[leaf, leaf].
        let mut t = tiled_with(2);
        // Insert a third with NO focus. Regression: it must NOT fall back to the
        // root Split and wrap the whole tree in a 50/50 split (which would hand the
        // new window half the workspace). It should land beside a leaf -> three
        // ~equal columns.
        t.tree.insert(3, None);
        let rects = t.compute(area(1200, 800));
        assert_eq!(rects.len(), 3, "all three windows present");
        let max_w = rects.iter().map(|(_, r)| r.size.w).max().unwrap();
        assert!(
            max_w < 500,
            "focus=None must not give any window ~half the workspace (max width {max_w}; thirds of 1200 ≈ 400)"
        );
        assert!(!overlaps_any(&rects), "tiled rects must not overlap");
    }

    // (a) One window fills the whole area minus the outer gap margin.
    #[test]
    fn one_window_fills_area_minus_gaps() {
        let t = tiled_with(1);
        let rects = t.compute(area(1000, 800));
        assert_eq!(rects.len(), 1);
        let (win, r) = rects[0];
        assert_eq!(win, 1);
        // Single leaf == root inset by a FULL gap on every side, so the wallpaper
        // shows around it by the same amount as an interior gutter.
        assert_eq!(r.loc, Point::from((gap(), gap())));
        assert_eq!(r.size, Size::from((1000 - 2 * gap(), 800 - 2 * gap())));
    }

    // (b) Two windows split 50/50 along the default (horizontal) orientation.
    #[test]
    fn two_windows_split_50_50() {
        let t = tiled_with(2);
        let mut rects = t.compute(area(1000, 800));
        rects.sort_by_key(|(_, r)| r.loc.x);
        assert_eq!(rects.len(), 2);

        // Work area after the FULL-gap outer margin: x in [g, 1000-g]; the shared
        // boundary is at its midpoint (500), and each side then loses gap()/2 at
        // that shared edge.
        let g = gap();
        let h = g / 2;
        let (_, left) = rects[0];
        let (_, right) = rects[1];
        // Left: from x=g to the gutter (500 - h).
        assert_eq!(left.loc, Point::from((g, g)));
        assert_eq!(left.size, Size::from((500 - h - g, 800 - 2 * g)));
        // Right: from (500 + h) to 1000-g.
        assert_eq!(right.loc, Point::from((500 + h, g)));
        assert_eq!(right.size, Size::from((1000 - g - (500 + h), 800 - 2 * g)));
        // Equal halves.
        assert_eq!(left.size.w, right.size.w);
        // gap() px between them.
        assert_eq!(right.loc.x - (left.loc.x + left.size.w), gap());
        assert!(!overlaps_any(&rects));
    }

    // (c) Three windows tile without overlap and union-cover the work area.
    #[test]
    fn three_windows_no_overlap_cover() {
        let t = tiled_with(3);
        let rects = t.compute(area(1200, 800));
        assert_eq!(rects.len(), 3);
        assert!(!overlaps_any(&rects));

        // They should span the full work area along x (first starts at the inset
        // margin, last ends at the inset right edge) and share full height.
        let mut by_x = rects.clone();
        by_x.sort_by_key(|(_, r)| r.loc.x);
        assert_eq!(by_x[0].1.loc.x, gap());
        let last = by_x.last().unwrap().1;
        assert_eq!(last.loc.x + last.size.w, 1200 - gap());
        for (_, r) in &rects {
            assert_eq!(r.loc.y, gap());
            assert_eq!(r.size.h, 800 - 2 * gap());
        }
    }

    // (d) Closing the middle of 3 reflows the survivors to fill the area.
    #[test]
    fn closing_middle_reflows_survivors() {
        let mut t = tiled_with(3);
        // Window 2 is the middle child of the root split.
        t.tree.remove(2);
        let rects = t.compute(area(1200, 800));
        assert_eq!(rects.len(), 2);
        let ids: Vec<WinId> = rects.iter().map(|(id, _)| *id).collect();
        assert!(ids.contains(&1) && ids.contains(&3) && !ids.contains(&2));
        assert!(!overlaps_any(&rects));
        // Survivors still cover the full width.
        let mut by_x = rects.clone();
        by_x.sort_by_key(|(_, r)| r.loc.x);
        assert_eq!(by_x[0].1.loc.x, gap());
        let last = by_x.last().unwrap().1;
        assert_eq!(last.loc.x + last.size.w, 1200 - gap());
    }

    // (e) A single-child split collapses on removal (tree shape, not just geo).
    #[test]
    fn single_child_split_collapses() {
        let mut t = tiled_with(2);
        // Root is a split of [leaf1, leaf2]. Removing one must collapse the split
        // so the root becomes the surviving leaf directly (no orphan split node).
        t.tree.remove(1);
        match t.tree.root.and_then(|r| t.tree.nodes.get(&r)) {
            Some(Node::Leaf { win }) => assert_eq!(*win, 2),
            other => panic!("expected root to collapse to a Leaf, got {other:?}"),
        }
        // Exactly one node remains (the leaf); the split was reaped.
        assert_eq!(t.tree.nodes.len(), 1);
        assert_eq!(t.tree.len(), 1);

        // And it now fills the area minus gaps, like a fresh single window.
        let rects = t.compute(area(1000, 800));
        assert_eq!(rects.len(), 1);
        assert_eq!(rects[0].1.size, Size::from((1000 - 2 * gap(), 800 - 2 * gap())));
    }

    // (f) Output-resize re-flows proportionally (same tree, different area).
    #[test]
    fn output_resize_reflows_proportionally() {
        let t = tiled_with(2);
        let small = t.compute(area(1000, 800));
        let large = t.compute(area(2000, 800));

        let mut s = small.clone();
        s.sort_by_key(|(_, r)| r.loc.x);
        let mut l = large.clone();
        l.sort_by_key(|(_, r)| r.loc.x);

        // Still 50/50 after the resize: each side's width roughly doubles.
        assert_eq!(s[0].1.size.w, s[1].1.size.w);
        assert_eq!(l[0].1.size.w, l[1].1.size.w);
        assert!(l[0].1.size.w > s[0].1.size.w);
        // Full-width coverage at the new size.
        assert_eq!(l[0].1.loc.x, gap());
        assert_eq!(l[1].1.loc.x + l[1].1.size.w, 2000 - gap());
        assert!(!overlaps_any(&large));
    }

    // (g) Configure-diff cache: arranging twice with the same area yields no
    //     second configure (tested at the compute/diff level, no Space needed).
    #[test]
    fn configure_diff_suppresses_second_pass() {
        let mut t = tiled_with(2);
        let a = area(1000, 800);

        let first = t.compute(a);
        let changed1 = t.diff(&first);
        // First pass: both windows are newly configured.
        assert_eq!(changed1.len(), 2);

        let second = t.compute(a);
        let changed2 = t.diff(&second);
        // Second identical pass: nothing changed -> no configures.
        assert!(
            changed2.is_empty(),
            "expected no re-configures, got {changed2:?}"
        );

        // A real change (resize) re-configures everyone again.
        let third = t.compute(area(1600, 800));
        let changed3 = t.diff(&third);
        assert_eq!(changed3.len(), 2);
    }

    // Extra: the diff cache forgets windows removed from the tree, so a recycled
    // WinId can't match a stale rect.
    #[test]
    fn diff_cache_drops_removed_windows() {
        let mut t = tiled_with(2);
        let a = area(1000, 800);
        let _ = t.diff(&t.compute(a));
        assert_eq!(t.configured.len(), 2);

        t.tree.remove(2);
        // Re-diff with only window 1 present; the cache must shrink to it.
        let changed = t.diff(&t.compute(a));
        assert_eq!(t.configured.len(), 1);
        assert!(t.configured.contains_key(&1));
        // Window 1's rect grew (now fills the area), so it re-configures.
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].0, 1);
    }

    // Extra: from_snapshot rebuilds an equivalent tree (used by SetLayout).
    #[test]
    fn from_snapshot_tiles_all_items() {
        let snap = LayoutSnapshot {
            items: vec![
                (1, area(0, 0), Placement::Floating),
                (2, area(0, 0), Placement::Floating),
                (3, area(0, 0), Placement::Floating),
            ],
        };
        let t = Tiled::from_snapshot(&snap);
        let rects = t.compute(area(1200, 800));
        assert_eq!(rects.len(), 3);
        assert!(!overlaps_any(&rects));
        assert!(covered(&rects) > 0);
    }

    // ---- Phase 3 (headless half): gutter hit-test + split-resize math ----

    fn width_of(rects: &[(WinId, Rectangle<i32, Logical>)], id: WinId) -> i32 {
        rects.iter().find(|(i, _)| *i == id).unwrap().1.size.w
    }

    #[test]
    fn gutter_hit_test_finds_the_boundary() {
        let mut t = tiled_with(2); // win1 | win2, vertical boundary at x≈500
        t.gutters = gutters_for(&t.tree, area(1000, 800));
        // On the centre strip -> hits the single gutter (boundary 0).
        let g = t.gutter_under(Point::from((500.0, 400.0)), 6);
        assert!(g.is_some(), "the centre boundary should hit a gutter");
        let g = g.unwrap();
        assert_eq!(g.boundary, 0);
        assert_eq!(g.axis, Orientation::Horizontal);
        assert_eq!(g.span, 1000 - 2 * gap()); // the split area, minus the outer margin
                                        // Deep inside the left tile is not a gutter.
        assert!(t.gutter_under(Point::from((120.0, 400.0)), 6).is_none());
    }

    #[test]
    fn resize_boundary_shifts_the_ratio_one_to_one() {
        let mut t = tiled_with(2);
        let split = t.tree.root.unwrap();
        let before = t.compute(area(1000, 800));
        // Move the boundary right by 20% of the span.
        t.tree.resize_boundary(split, 0, 0.2);
        let after = t.compute(area(1000, 800));
        // Left grew ~200px, right shrank ~200px; combined width unchanged.
        assert!(width_of(&after, 1) >= width_of(&before, 1) + 180);
        assert!(width_of(&after, 2) <= width_of(&before, 2) - 180);
        assert_eq!(
            width_of(&before, 1) + width_of(&before, 2),
            width_of(&after, 1) + width_of(&after, 2),
            "the two tiles' combined width is preserved",
        );
    }

    #[test]
    fn resize_boundary_clamps_to_a_minimum() {
        let mut t = tiled_with(2);
        let split = t.tree.root.unwrap();
        t.tree.resize_boundary(split, 0, 5.0); // absurd overshoot
        let after = t.compute(area(1000, 800));
        assert!(
            width_of(&after, 2) > 20,
            "the shrunk tile keeps a minimum width, got {}",
            width_of(&after, 2)
        );
    }

    #[test]
    fn resize_first_boundary_leaves_non_adjacent_tile_alone() {
        let mut t = tiled_with(3); // win1 | win2 | win3 (one 3-child split)
        let split = t.tree.root.unwrap();
        let before = t.compute(area(1200, 800));
        t.tree.resize_boundary(split, 0, 0.1); // boundary between win1 and win2
        let after = t.compute(area(1200, 800));
        assert_eq!(
            width_of(&after, 3),
            width_of(&before, 3),
            "win3 isn't adjacent to boundary 0 — it must not move",
        );
        assert!(width_of(&after, 1) > width_of(&before, 1), "win1 grew");
        assert!(width_of(&after, 2) < width_of(&before, 2), "win2 shrank");
    }

    // ---- Feature A: preset (non-BSP) tiling strategies ----

    fn ids(n: WinId) -> Vec<WinId> {
        (1..=n).collect()
    }

    #[test]
    fn rows_makes_equal_cells_along_the_wider_axis_and_tiles_exactly() {
        let a = area(1000, 600); // landscape → equal columns
        let r = rows(a, &ids(4));
        assert_eq!(r.len(), 4);
        assert!(!overlaps_any(&r));
        assert_eq!(
            covered(&r),
            1000 * 600,
            "columns must cover the area exactly"
        );
        for (_, rect) in &r {
            assert_eq!(rect.size.h, 600, "each column is full height");
            assert!((rect.size.w - 250).abs() <= 1, "columns are ~equal width");
        }
    }

    #[test]
    fn rows_stacks_when_portrait() {
        let a = area(600, 1000); // portrait → split along the taller axis (rows)
        let r = rows(a, &ids(3));
        assert_eq!(r.len(), 3);
        assert!(!overlaps_any(&r));
        assert_eq!(covered(&r), 600 * 1000);
        for (_, rect) in &r {
            assert_eq!(rect.size.w, 600, "each row is full width");
        }
    }

    #[test]
    fn monocle_gives_every_window_the_whole_area() {
        let a = area(800, 600);
        let m = monocle(a, &ids(3));
        assert_eq!(m.len(), 3);
        assert!(m.iter().all(|(_, r)| *r == a), "all windows fill the area");
    }

    #[test]
    fn dwindle_tiles_exactly_and_areas_decay() {
        let a = area(1000, 800);
        let f = fib(a, &ids(4), 0.5, true);
        assert_eq!(f.len(), 4);
        assert!(!overlaps_any(&f), "dwindle tiles must not overlap");
        assert_eq!(
            covered(&f),
            1000 * 800,
            "dwindle must cover the area exactly"
        );
        let areas: Vec<i64> = f
            .iter()
            .map(|(_, r)| r.size.w as i64 * r.size.h as i64)
            .collect();
        for w in areas.windows(2) {
            assert!(w[0] >= w[1], "each region is no larger than the previous");
        }
        assert!(
            areas[0] > areas[3],
            "the first window is much larger than the last"
        );
    }

    #[test]
    fn spiral_tiles_exactly_without_overlap() {
        let a = area(1200, 800);
        let f = fib(a, &ids(5), 0.5, false);
        assert_eq!(f.len(), 5);
        assert!(!overlaps_any(&f), "spiral tiles must not overlap");
        assert_eq!(
            covered(&f),
            1200 * 800,
            "spiral must cover the area exactly"
        );
    }

    #[test]
    fn single_window_fills_the_area_in_every_strategy() {
        let a = area(900, 700);
        assert_eq!(rows(a, &ids(1))[0].1, a);
        assert_eq!(monocle(a, &ids(1))[0].1, a);
        assert_eq!(fib(a, &ids(1), 0.5, true)[0].1, a);
        assert_eq!(fib(a, &ids(1), 0.5, false)[0].1, a);
    }

    #[test]
    fn compute_dispatches_on_strategy_and_gaps_tiles() {
        // Via the real compute() path (collect_leaves → strategy fn → gap() inset).
        let mut t = tiled_with(3);
        t.strategy = TilingStrategy::Rows;
        let r = t.compute(area(1000, 600));
        assert_eq!(r.len(), 3);
        assert!(!overlaps_any(&r));
        // Gapped, so strictly inside the area and not exactly covering it.
        assert!(covered(&r) < 1000 * 600);
        assert!(r.iter().all(|(_, rect)| rect.size.w > 0 && rect.size.h > 0));
    }

    #[test]
    fn monocle_compute_fills_the_whole_area_with_no_gap() {
        let mut t = tiled_with(3);
        t.strategy = TilingStrategy::Monocle;
        let a = area(800, 600);
        let r = t.compute(a);
        assert_eq!(r.len(), 3, "monocle still tracks every window");
        // The contract is "every window fills the work area" — compute must NOT
        // shrink them with the inter-tile gap inset (regression: Macroscope High).
        assert!(
            r.iter().all(|(_, rect)| *rect == a),
            "monocle windows must fill the whole work area, got {r:?}"
        );
    }

    #[test]
    fn overcrowded_rows_still_places_every_window() {
        // More windows than pixels along the split axis: every window must still
        // get a (clamped ≥1px) tile via compute(), never dropped to a stale spot.
        let mut t = Tiled::with_strategy(TilingStrategy::Rows);
        for id in 1..=20u64 {
            t.tree.insert(id, t.last_focus);
            t.last_focus = Some(id);
        }
        let r = t.compute(area(10, 400)); // 10px wide, 20 windows
        assert_eq!(r.len(), 20, "every window still gets geometry");
        assert!(r
            .iter()
            .all(|(_, rect)| rect.size.w >= 1 && rect.size.h >= 1));
    }

    #[test]
    fn only_bsp_exposes_gutters() {
        let mut t = tiled_with(2); // two tiles → BSP has the boundary between them
        assert!(
            !t.recompute_gutters(area(1000, 800)).is_empty(),
            "BSP must expose the split boundary as a gutter"
        );
        // The fixed-ratio strategies have no draggable boundaries, so a press there
        // can't start a resize (it falls through to focus).
        for s in [
            TilingStrategy::Rows,
            TilingStrategy::Monocle,
            TilingStrategy::Spiral,
            TilingStrategy::Dwindle,
        ] {
            t.strategy = s;
            assert!(
                t.recompute_gutters(area(1000, 800)).is_empty(),
                "{s:?} must expose no gutters"
            );
        }
    }

    // ---- Feature B: drag-to-tile drop zones + tree mutation (pure cores) ----

    #[test]
    fn classify_zone_picks_the_nearest_edge_else_swaps() {
        let r = area(1000, 800);
        let side = |x, y| classify_zone(1, r, Point::from((x, y))).0;
        assert!(matches!(
            side(50, 400),
            DropZone::SplitLeaf {
                side: Side::Left,
                ..
            }
        ));
        assert!(matches!(
            side(950, 400),
            DropZone::SplitLeaf {
                side: Side::Right,
                ..
            }
        ));
        assert!(matches!(
            side(500, 40),
            DropZone::SplitLeaf {
                side: Side::Top,
                ..
            }
        ));
        assert!(matches!(
            side(500, 760),
            DropZone::SplitLeaf {
                side: Side::Bottom,
                ..
            }
        ));
        assert!(matches!(side(500, 400), DropZone::Swap { .. }));
        // Left preview = left half of the rect.
        let (_, prev) = classify_zone(1, r, Point::from((50, 400)));
        assert_eq!(
            prev,
            Rectangle::new(Point::from((0, 0)), Size::from((500, 800)))
        );
    }

    #[test]
    fn drop_split_relocates_dragged_beside_target() {
        // win1 | win2 | win3 (BSP columns); drag win1 onto win3's RIGHT edge.
        let mut t = tiled_with(3);
        let a = area(1200, 800);
        let win3 = *t.compute(a).iter().find(|(w, _)| *w == 3).unwrap();
        let p = Point::from((
            (win3.1.loc.x + win3.1.size.w - 10) as f64,
            (win3.1.loc.y + 400) as f64,
        ));
        let (zone, _) = t.classify_drop(a, p).unwrap();
        assert!(matches!(
            zone,
            DropZone::SplitLeaf {
                side: Side::Right,
                ..
            }
        ));
        t.apply_drop(1, zone);
        assert_wellformed(&t);
        let after = t.compute(a);
        assert_eq!(after.len(), 3, "still three windows after the move");
        let x = |id| after.iter().find(|(w, _)| *w == id).unwrap().1.loc.x;
        assert!(x(1) > x(2) && x(1) > x(3), "win1 moved to the far right");
    }

    #[test]
    fn drop_center_stacks_windows() {
        let mut t = tiled_with(2); // win1 | win2
        let a = area(1000, 800);
        let r1 = *t.compute(a).iter().find(|(w, _)| *w == 1).unwrap();
        let center = Point::from((
            (r1.1.loc.x + r1.1.size.w / 2) as f64,
            (r1.1.loc.y + r1.1.size.h / 2) as f64,
        ));
        let (zone, _) = t.classify_drop(a, center).unwrap();
        assert!(matches!(zone, DropZone::Swap { .. }));
        t.apply_drop(2, zone); // drag win2 onto win1's centre → stack
        assert_wellformed(&t);
        // win1 + win2 now share one tile (both at the same content rect), with win2
        // (dragged) active/on top. The other tile is gone — one stacked slot.
        let after = t.compute(a);
        assert_eq!(after.len(), 2, "both windows present (stacked)");
        let r2 = after.iter().find(|(w, _)| *w == 2).unwrap().1;
        let other = after.iter().find(|(w, _)| *w == 1).unwrap().1;
        assert_eq!(r2, other, "stacked windows share the same content rect");
        // Active window (win2) is emitted last → on top.
        assert_eq!(
            after.last().unwrap().0,
            2,
            "dragged window is the active tab"
        );
    }

    #[test]
    fn self_drop_is_a_noop_snap_back() {
        let mut t = tiled_with(2);
        let a = area(1000, 800);
        let before = t.compute(a);
        let r1 = before.iter().find(|(w, _)| *w == 1).unwrap().1;
        let center = Point::from((
            (r1.loc.x + r1.size.w / 2) as f64,
            (r1.loc.y + r1.size.h / 2) as f64,
        ));
        let (zone, _) = t.classify_drop(a, center).unwrap();
        t.apply_drop(1, zone); // drag win1 onto its own tile → no-op
        assert_eq!(
            before,
            t.compute(a),
            "dropping a window on itself changes nothing"
        );
    }

    #[test]
    fn empty_tree_drop_is_into_empty_only_inside_the_area() {
        let t = Tiled::new();
        let a = area(1000, 800);
        // Inside → IntoEmpty.
        let (zone, prev) = t.classify_drop(a, Point::from((500.0, 400.0))).unwrap();
        assert!(matches!(zone, DropZone::IntoEmpty));
        assert_eq!(prev, a);
        // Outside the work area → no drop (released off-screen, snap back/ignore).
        assert!(t.classify_drop(a, Point::from((1500.0, 400.0))).is_none());
        assert!(t.classify_drop(a, Point::from((-20.0, 400.0))).is_none());
    }

    #[test]
    fn into_empty_inserts_the_dragged_window() {
        // A window not yet in the tree dropped onto an empty tiled workspace becomes
        // its first leaf (not a no-op snap-back).
        let mut t = Tiled::new();
        t.apply_drop(7, DropZone::IntoEmpty);
        let r = t.compute(area(1000, 800));
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, 7);
    }

    #[test]
    fn preset_strategies_have_no_drop_zones() {
        let mut t = tiled_with(3);
        for s in [
            TilingStrategy::Rows,
            TilingStrategy::Monocle,
            TilingStrategy::Spiral,
            TilingStrategy::Dwindle,
        ] {
            t.strategy = s;
            assert!(
                t.classify_drop(area(1000, 800), Point::from((500.0, 400.0)))
                    .is_none(),
                "{s:?} exposes no drop zones (a drag there snaps back)"
            );
        }
    }

    /// Assert the tree is a proper tree: every node reachable from the root exactly
    /// once (no cycles / shared subtrees), every leaf's `WinId` matching the reverse
    /// index, and the reachable leaf count equalling the index size. Catches the
    /// `split_leaf` ordering corruption (cycle → "reached twice"; orphan → leaf-count
    /// mismatch) structurally, not by HashMap-iteration luck.
    fn assert_wellformed(t: &Tiled) {
        fn walk(tree: &Tree, id: NodeId, seen: &mut HashSet<NodeId>, leaves: &mut usize) {
            assert!(
                seen.insert(id),
                "node {id} reached twice — cycle or shared subtree"
            );
            match tree.nodes.get(&id) {
                Some(Node::Leaf { win }) => {
                    *leaves += 1;
                    assert_eq!(
                        tree.leaves.get(win),
                        Some(&id),
                        "reverse index wrong for win {win}"
                    );
                }
                Some(Node::Stack { wins, active }) => {
                    assert!(wins.len() >= 2, "a stack must hold >= 2 windows");
                    assert!(*active < wins.len(), "stack active index out of range");
                    for win in wins {
                        *leaves += 1;
                        assert_eq!(
                            tree.leaves.get(win),
                            Some(&id),
                            "reverse index wrong for stacked win {win}"
                        );
                    }
                }
                Some(Node::Split {
                    children, sizes, ..
                }) => {
                    assert_eq!(
                        children.len(),
                        sizes.len(),
                        "children/sizes length mismatch"
                    );
                    for &c in children {
                        walk(tree, c, seen, leaves);
                    }
                }
                None => panic!("dangling node id {id}"),
            }
        }
        let mut seen = HashSet::new();
        let mut leaves = 0;
        if let Some(root) = t.tree.root {
            walk(&t.tree, root, &mut seen, &mut leaves);
        }
        assert_eq!(
            leaves,
            t.tree.leaves.len(),
            "{leaves} reachable leaves but the index holds {}",
            t.tree.leaves.len()
        );
    }

    #[test]
    fn repeated_drops_keep_the_tree_wellformed() {
        // Stress split_leaf/relocate across sides + targets; the tree must stay a
        // valid tree and keep all four windows after every drop (regression guard
        // for the split_leaf parent-resolution-order bug).
        let mut t = tiled_with(4);
        let a = area(1200, 800);
        assert_wellformed(&t);
        let drops = [
            (1u64, Side::Right),
            (4, Side::Top),
            (2, Side::Bottom),
            (3, Side::Left),
        ];
        for (dragged, side) in drops {
            let target_win = (1..=4).find(|w| *w != dragged).unwrap();
            let target_leaf = *t.tree.leaves.get(&target_win).unwrap();
            t.apply_drop(
                dragged,
                DropZone::SplitLeaf {
                    leaf: target_leaf,
                    side,
                },
            );
            assert_wellformed(&t);
            assert_eq!(t.compute(a).len(), 4, "all four windows still present");
        }
    }

    // ---- Window stacking ----

    #[test]
    fn stack_onto_builds_and_grows_a_stack() {
        let mut t = tiled_with(3); // win1 | win2 | win3
        let a = area(1200, 800);
        let leaf1 = *t.tree.leaves.get(&1).unwrap();
        t.tree.stack_onto(leaf1, 2); // leaf -> 2-stack [1,2]
        assert_wellformed(&t);
        let node = *t.tree.leaves.get(&1).unwrap();
        t.tree.stack_onto(node, 3); // grow -> [1,2,3]
        assert_wellformed(&t);
        // One tile now holds all three at the same content rect; active (last
        // stacked = win3) is emitted last.
        let r = t.compute(a);
        assert_eq!(r.len(), 3);
        assert_eq!(r.last().unwrap().0, 3, "most-recently-stacked is active");
        let rect0 = r[0].1;
        assert!(
            r.iter().all(|(_, rr)| *rr == rect0),
            "stack shares one rect"
        );
    }

    #[test]
    fn stack_onto_split_target_is_a_noop_and_keeps_dragged() {
        // Regression: stack_onto must validate the target BEFORE evicting `dragged`,
        // or a non-terminal (split) target would lose the window entirely.
        let mut t = tiled_with(3);
        let a = area(1200, 800);
        let root = t.tree.root.unwrap(); // root is a Split with 3 children
        assert!(matches!(t.tree.nodes.get(&root), Some(Node::Split { .. })));
        t.tree.stack_onto(root, 2); // target is a split → no-op
        assert_wellformed(&t);
        let r = t.compute(a);
        assert_eq!(r.len(), 3, "all three windows survive");
        assert!(r.iter().any(|(w, _)| *w == 2), "dragged win2 not lost");
    }

    #[test]
    fn tab_bars_one_strip_per_stack_segments_cover_width() {
        let mut t = tiled_with(2);
        let leaf1 = *t.tree.leaves.get(&1).unwrap();
        t.tree.stack_onto(leaf1, 2); // [1,2] active=win2
        let a = area(1000, 800);
        let bars = t.recompute_tabs(a);
        assert_eq!(bars.len(), 1, "one tab strip for the one stack");
        let bar = &bars[0];
        assert_eq!(bar.tabs.len(), 2);
        // Active flag matches the stack (win2 active).
        assert!(bar.tabs.iter().find(|s| s.win == 2).unwrap().active);
        assert!(!bar.tabs.iter().find(|s| s.win == 1).unwrap().active);
        // Strip sits in the TAB_BAR_H band above the (shared) content rect.
        let content = t.compute(a).iter().find(|(w, _)| *w == 1).unwrap().1;
        assert_eq!(bar.tabs[0].rect.loc.y, content.loc.y - TAB_BAR_H);
        assert!(bar.tabs.iter().all(|s| s.rect.size.h == TAB_BAR_H));
        // Segments tile the strip width with no overlap and full coverage.
        let total: i32 = bar.tabs.iter().map(|s| s.rect.size.w).sum();
        assert_eq!(total, content.size.w, "tabs cover the strip width exactly");
        assert_eq!(bar.tabs[0].rect.loc.x, content.loc.x);
    }

    #[test]
    fn click_tab_switches_active_window() {
        let mut t = tiled_with(2);
        let leaf1 = *t.tree.leaves.get(&1).unwrap();
        t.tree.stack_onto(leaf1, 2); // active = win2 (last stacked)
        let a = area(1000, 800);
        t.tabs = t.recompute_tabs(a);
        // Click the win1 tab → win1 becomes active (emitted last in compute).
        let seg1 = *t.tabs[0].tabs.iter().find(|s| s.win == 1).unwrap();
        let p = Point::from((
            (seg1.rect.loc.x + seg1.rect.size.w / 2) as f64,
            (seg1.rect.loc.y + TAB_BAR_H / 2) as f64,
        ));
        assert_eq!(t.click_tab(p), Some(1), "win1 tab hit → win1 now active");
        assert_eq!(t.compute(a).last().unwrap().0, 1, "win1 now active/on top");
        // The clicked tab becomes the focused leaf, so a later split lands beside it.
        assert_eq!(t.last_focus, Some(1), "click_tab updates last_focus");
        // Near-miss inside the strip still switches (no fall-through to deactivate):
        // the strip's far right edge resolves to the last segment, not None.
        let strip = &t.tabs[0];
        let x1 = strip.tabs.last().unwrap().rect;
        let edge = Point::from((
            (x1.loc.x + x1.size.w - 1) as f64,
            (x1.loc.y + TAB_BAR_H / 2) as f64,
        ));
        let last_win = strip.tabs.last().unwrap().win;
        assert_eq!(
            t.click_tab(edge),
            Some(last_win),
            "right-edge click hits last tab"
        );
        // A click outside any tab strip is not a hit.
        assert_eq!(t.click_tab(Point::from((10.0, 700.0))), None);
    }

    #[test]
    fn detach_pops_window_out_of_stack() {
        let mut t = tiled_with(2);
        let leaf1 = *t.tree.leaves.get(&1).unwrap();
        t.tree.stack_onto(leaf1, 2); // stack [1,2] — both share one tile
        assert_wellformed(&t);
        let a = area(1000, 800);
        let stacked = t.compute(a);
        assert_eq!(stacked.len(), 2);
        assert_eq!(stacked[0].1, stacked[1].1, "stacked windows share a rect");

        t.tree.detach(2); // pop win2 into its own tile beside the (now-leaf) stack
        assert_wellformed(&t);
        let r = t.compute(a);
        assert_eq!(r.len(), 2);
        assert_ne!(
            r[0].1, r[1].1,
            "detached window no longer shares the stack's rect"
        );
        assert!(
            t.recompute_tabs(a).is_empty(),
            "the 2-stack collapsed, so there are no tab strips left"
        );
    }

    #[test]
    fn tab_detach_button_hit_pops_out() {
        let mut t = tiled_with(2);
        let leaf1 = *t.tree.leaves.get(&1).unwrap();
        t.tree.stack_onto(leaf1, 2);
        let a = area(1000, 800);
        t.tabs = t.recompute_tabs(a);
        // Click the detach button (right TAB_DETACH_W px) of win1's segment.
        let seg = *t.tabs[0].tabs.iter().find(|s| s.win == 1).unwrap();
        let btn = Point::from((
            (seg.rect.loc.x + seg.rect.size.w - crate::layout::TAB_DETACH_W / 2) as f64,
            (seg.rect.loc.y + TAB_BAR_H / 2) as f64,
        ));
        assert_eq!(t.tab_detach(btn), Some(1), "button hit detaches win1");
        // The label area (left side) is NOT the button: it switches, not detaches.
        t.tabs = t.recompute_tabs(a); // rebuild — but the stack is gone now
        assert!(t.tabs.is_empty(), "stack dissolved after detach");
    }

    #[test]
    fn stack_onto_own_stack_is_a_noop() {
        // Regression: centre-drop a tab onto its OWN stack tile must not pop-then-
        // lose it (the pop could collapse a 2-stack to a leaf, dropping the re-add).
        let mut t = tiled_with(2);
        let leaf1 = *t.tree.leaves.get(&1).unwrap();
        t.tree.stack_onto(leaf1, 2); // stack [1,2]
        let node = *t.tree.leaves.get(&2).unwrap();
        t.tree.stack_onto(node, 2); // drop win2 onto its own stack → no-op
        assert_wellformed(&t);
        let r = t.compute(area(1000, 800));
        assert_eq!(r.len(), 2, "both windows still stacked");
        assert!(r.iter().any(|(w, _)| *w == 2), "win2 not lost");
    }

    #[test]
    fn removing_stacked_window_collapses_to_leaf_then_empties() {
        let mut t = tiled_with(2);
        let leaf1 = *t.tree.leaves.get(&1).unwrap();
        t.tree.stack_onto(leaf1, 2); // stack [1,2]
        assert_wellformed(&t);
        t.tree.remove(2); // -> collapses to a plain leaf (win1)
        assert_wellformed(&t);
        let r = t.compute(area(1000, 800));
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, 1, "survivor is win1 as a leaf");
        t.tree.remove(1);
        assert!(t.compute(area(1000, 800)).is_empty(), "now empty");
    }

    #[test]
    fn retain_leaves_reaps_a_stacked_window() {
        let mut t = tiled_with(2);
        let leaf1 = *t.tree.leaves.get(&1).unwrap();
        t.tree.stack_onto(leaf1, 2);
        // win2 vanished without forget(): only win1 is live.
        let live: HashSet<WinId> = [1u64].into_iter().collect();
        t.tree.retain_leaves(&live);
        assert_wellformed(&t);
        let r = t.compute(area(1000, 800));
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, 1);
    }
}
