//! Binary space partitioning (BSP) pane tree layout for detachable/repositionable panes.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::display::SizeInfo;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PaneId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TabId(pub u64);

pub fn next_pane_id() -> PaneId {
    PaneId(NEXT_ID.fetch_add(1, Ordering::Relaxed))
}

pub fn next_tab_id() -> TabId {
    TabId(NEXT_ID.fetch_add(1, Ordering::Relaxed))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitAxis {
    /// Side-by-side (left | right).
    Horizontal,
    /// Stacked (top / bottom).
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusDirection {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaneRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl PaneRect {
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self { x, y, width: width.max(0.0), height: height.max(0.0) }
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.width && py >= self.y && py < self.y + self.height
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.width * 0.5, self.y + self.height * 0.5)
    }

    pub fn to_size_info(self, cell_width: f32, cell_height: f32) -> SizeInfo {
        let cw = cell_width.max(1.0);
        let ch = cell_height.max(1.0);
        let w = self.width.round().max(cw * 2.0);
        let h = self.height.round().max(ch);
        let cols = (w / cw).floor().max(2.0);
        let rows = (h / ch).floor().max(1.0);
        let pad_x = ((w - cols * cw) * 0.5).floor().max(0.0);
        let pad_y = ((h - rows * ch) * 0.5).floor().max(0.0);
        SizeInfo::new(w, h, cw, ch, pad_x, pad_y, false)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DividerRect {
    pub axis: SplitAxis,
    pub rect: PaneRect,
    /// Index path or first-pane anchor used to adjust split ratio on drag.
    pub first_anchor: PaneId,
}

#[derive(Clone, Debug)]
pub enum PaneNode {
    Leaf(PaneId),
    Split {
        axis: SplitAxis,
        ratio: f32,
        first: Box<PaneNode>,
        second: Box<PaneNode>,
    },
}

impl PaneNode {
    pub fn contains(&self, id: PaneId) -> bool {
        match self {
            Self::Leaf(leaf) => *leaf == id,
            Self::Split { first, second, .. } => first.contains(id) || second.contains(id),
        }
    }

    pub fn first_leaf(&self) -> PaneId {
        match self {
            Self::Leaf(id) => *id,
            Self::Split { first, .. } => first.first_leaf(),
        }
    }

    pub fn leaf_ids(&self, out: &mut Vec<PaneId>) {
        match self {
            Self::Leaf(id) => out.push(*id),
            Self::Split { first, second, .. } => {
                first.leaf_ids(out);
                second.leaf_ids(out);
            },
        }
    }

    pub fn leaf_count(&self) -> usize {
        match self {
            Self::Leaf(_) => 1,
            Self::Split { first, second, .. } => first.leaf_count() + second.leaf_count(),
        }
    }

    /// Split `target` into `(target, new_id)` or `(new_id, target)`.
    pub fn split_pane(&mut self, target: PaneId, new_id: PaneId, axis: SplitAxis, after: bool) -> bool {
        match self {
            Self::Leaf(id) if *id == target => {
                let existing = Box::new(Self::Leaf(target));
                let added = Box::new(Self::Leaf(new_id));
                *self = if after {
                    Self::Split { axis, ratio: 0.5, first: existing, second: added }
                } else {
                    Self::Split { axis, ratio: 0.5, first: added, second: existing }
                };
                true
            },
            Self::Leaf(_) => false,
            Self::Split { first, second, .. } => {
                first.split_pane(target, new_id, axis, after)
                    || second.split_pane(target, new_id, axis, after)
            },
        }
    }

    /// Remove `target` from tree, collapsing its parent split. Returns `Some(next_focus)` if removed.
    pub fn remove_pane(&mut self, target: PaneId) -> Option<PaneId> {
        match self {
            Self::Leaf(_) => None,
            Self::Split { first, second, .. } => {
                if matches!(**first, Self::Leaf(id) if id == target) {
                    let replacement = std::mem::replace(second.as_mut(), Self::Leaf(target));
                    *self = replacement;
                    return Some(self.first_leaf());
                }
                if matches!(**second, Self::Leaf(id) if id == target) {
                    let replacement = std::mem::replace(first.as_mut(), Self::Leaf(target));
                    *self = replacement;
                    return Some(self.first_leaf());
                }
                first.remove_pane(target).or_else(|| second.remove_pane(target))
            },
        }
    }

    pub fn swap_panes(&mut self, a: PaneId, b: PaneId) -> bool {
        if a == b || !self.contains(a) || !self.contains(b) {
            return false;
        }
        self.replace_pair(a, b);
        true
    }

    fn replace_pair(&mut self, a: PaneId, b: PaneId) {
        match self {
            Self::Leaf(id) => {
                if *id == a {
                    *id = b;
                } else if *id == b {
                    *id = a;
                }
            },
            Self::Split { first, second, .. } => {
                first.replace_pair(a, b);
                second.replace_pair(a, b);
            },
        }
    }

    /// Move `target` next to `anchor` with given split axis & side (within the same tab).
    pub fn move_pane_to(
        &mut self,
        target: PaneId,
        anchor: PaneId,
        axis: SplitAxis,
        after: bool,
    ) -> bool {
        if target == anchor || !self.contains(target) || !self.contains(anchor) {
            return false;
        }
        if self.remove_pane(target).is_none() {
            return false;
        }
        self.split_pane(anchor, target, axis, after)
    }

    /// Compute pixel rectangles for all leaf panes and split dividers.
    pub fn compute_layout(
        &self,
        bounds: PaneRect,
        divider_px: f32,
        panes: &mut Vec<(PaneId, PaneRect)>,
        dividers: &mut Vec<DividerRect>,
    ) {
        match self {
            Self::Leaf(id) => panes.push((*id, bounds)),
            Self::Split { axis, ratio, first, second } => {
                let ratio = ratio.clamp(0.12, 0.88);
                match axis {
                    SplitAxis::Horizontal => {
                        let avail = (bounds.width - divider_px).max(4.0);
                        let w1 = (avail * ratio).round();
                        let w2 = (avail - w1).max(2.0);
                        let r1 = PaneRect::new(bounds.x, bounds.y, w1, bounds.height);
                        let div = PaneRect::new(bounds.x + w1, bounds.y, divider_px, bounds.height);
                        let r2 = PaneRect::new(bounds.x + w1 + divider_px, bounds.y, w2, bounds.height);
                        dividers.push(DividerRect {
                            axis: *axis,
                            rect: div,
                            first_anchor: first.first_leaf(),
                        });
                        first.compute_layout(r1, divider_px, panes, dividers);
                        second.compute_layout(r2, divider_px, panes, dividers);
                    },
                    SplitAxis::Vertical => {
                        let avail = (bounds.height - divider_px).max(4.0);
                        let h1 = (avail * ratio).round();
                        let h2 = (avail - h1).max(2.0);
                        let r1 = PaneRect::new(bounds.x, bounds.y, bounds.width, h1);
                        let div = PaneRect::new(bounds.x, bounds.y + h1, bounds.width, divider_px);
                        let r2 = PaneRect::new(bounds.x, bounds.y + h1 + divider_px, bounds.width, h2);
                        dividers.push(DividerRect {
                            axis: *axis,
                            rect: div,
                            first_anchor: first.first_leaf(),
                        });
                        first.compute_layout(r1, divider_px, panes, dividers);
                        second.compute_layout(r2, divider_px, panes, dividers);
                    },
                }
            },
        }
    }

    /// Update split ratio for the split whose first branch starts with `anchor`.
    pub fn set_ratio_at_mouse(&mut self, anchor: PaneId, bounds: PaneRect, px: f32, py: f32, divider_px: f32) -> bool {
        match self {
            Self::Leaf(_) => false,
            Self::Split { axis, ratio, first, second } => {
                if first.first_leaf() == anchor {
                    let new_ratio = match axis {
                        SplitAxis::Horizontal => {
                            let avail = (bounds.width - divider_px).max(1.0);
                            ((px - bounds.x) / avail).clamp(0.12, 0.88)
                        },
                        SplitAxis::Vertical => {
                            let avail = (bounds.height - divider_px).max(1.0);
                            ((py - bounds.y) / avail).clamp(0.12, 0.88)
                        },
                    };
                    *ratio = new_ratio;
                    return true;
                }
                let ratio_val = ratio.clamp(0.12, 0.88);
                let (r1, r2) = match axis {
                    SplitAxis::Horizontal => {
                        let avail = (bounds.width - divider_px).max(4.0);
                        let w1 = (avail * ratio_val).round();
                        let w2 = (avail - w1).max(2.0);
                        (
                            PaneRect::new(bounds.x, bounds.y, w1, bounds.height),
                            PaneRect::new(bounds.x + w1 + divider_px, bounds.y, w2, bounds.height),
                        )
                    },
                    SplitAxis::Vertical => {
                        let avail = (bounds.height - divider_px).max(4.0);
                        let h1 = (avail * ratio_val).round();
                        let h2 = (avail - h1).max(2.0);
                        (
                            PaneRect::new(bounds.x, bounds.y, bounds.width, h1),
                            PaneRect::new(bounds.x, bounds.y + h1 + divider_px, bounds.width, h2),
                        )
                    },
                };
                if first.contains(anchor) {
                    first.set_ratio_at_mouse(anchor, r1, px, py, divider_px)
                } else {
                    second.set_ratio_at_mouse(anchor, r2, px, py, divider_px)
                }
            },
        }
    }

    pub fn navigate_focus(&self, current: PaneId, dir: FocusDirection, bounds: PaneRect, divider_px: f32) -> Option<PaneId> {
        let mut panes = Vec::new();
        let mut divs = Vec::new();
        self.compute_layout(bounds, divider_px, &mut panes, &mut divs);
        let (_, cur_rect) = panes.iter().find(|&&(id, _)| id == current)?;
        let (cx, cy) = cur_rect.center();

        panes
            .iter()
            .filter(|&&(id, _)| id != current)
            .filter(|(_, r)| {
                let (rx, ry) = r.center();
                match dir {
                    FocusDirection::Left => rx < cx - 1.0,
                    FocusDirection::Right => rx > cx + 1.0,
                    FocusDirection::Up => ry < cy - 1.0,
                    FocusDirection::Down => ry > cy + 1.0,
                }
            })
            .min_by(|(_, a), (_, b)| {
                let (ax, ay) = a.center();
                let (bx, by) = b.center();
                let da = (ax - cx).hypot(ay - cy);
                let db = (bx - cx).hypot(by - cy);
                da.total_cmp(&db)
            })
            .map(|&(id, _)| id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_move_swap_and_remove_panes() {
        let p1 = next_pane_id();
        let p2 = next_pane_id();
        let p3 = next_pane_id();
        let mut root = PaneNode::Leaf(p1);
        assert!(root.split_pane(p1, p2, SplitAxis::Horizontal, true));
        assert!(root.split_pane(p2, p3, SplitAxis::Vertical, true));
        assert_eq!(root.leaf_count(), 3);

        let bounds = PaneRect::new(0.0, 24.0, 1000.0, 600.0);
        let mut rects = Vec::new();
        let mut divs = Vec::new();
        root.compute_layout(bounds, 4.0, &mut rects, &mut divs);
        assert_eq!(rects.len(), 3);
        assert_eq!(divs.len(), 2);

        assert_eq!(root.navigate_focus(p1, FocusDirection::Right, bounds, 4.0), Some(p2));
        assert_eq!(root.navigate_focus(p2, FocusDirection::Down, bounds, 4.0), Some(p3));

        assert!(root.move_pane_to(p3, p1, SplitAxis::Vertical, false));
        let mut ids = Vec::new();
        root.leaf_ids(&mut ids);
        assert_eq!(ids, vec![p3, p1, p2]);

        assert!(root.swap_panes(p3, p2));
        ids.clear();
        root.leaf_ids(&mut ids);
        assert_eq!(ids, vec![p2, p1, p3]);

        assert!(root.remove_pane(p1).is_some());
        assert_eq!(root.leaf_count(), 2);
    }
}
