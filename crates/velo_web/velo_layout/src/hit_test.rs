//! Stacking-context ordered hit-testing (`hit_test` / `element_from_point`) and
//! geometric queries (`get_bounding_client_rect`).

use crate::box_tree::{BoxId, BoxKind, LayoutBox, LayoutTree, OverflowMode, Rect};
use velo_dom::NodeId;
use velo_style::Position;

/// Returns `true` if `b` establishes a CSS stacking context (`z-index` on positioned box,
/// `opacity < 1.0`, or `position: fixed`/`sticky`).
#[must_use]
pub fn establishes_stacking_context(b: &LayoutBox) -> bool {
    (b.style.position != Position::Static && b.style.z_index.is_some())
        || b.style.opacity < 1.0
        || matches!(b.style.position, Position::Fixed | Position::Sticky)
}

/// Returns the topmost DOM element `NodeId` at viewport point `(x, y)` respecting
/// stacking context `z-index` order, `overflow` clipping, `position: fixed`, and
/// `pointer-events: none`.
#[must_use]
pub fn hit_test(tree: &LayoutTree, viewport_x: f32, viewport_y: f32) -> Option<NodeId> {
    let root = tree.root?;
    let mut painted_order: Vec<(i32, usize, BoxId, Option<Rect>)> = Vec::new();
    let mut seq = 0_usize;
    collect_paint_list(tree, root, None, 0, &mut seq, &mut painted_order);

    // Sort in CSS painting order: ascending `(stacking_z, tree_order)`, then test in reverse
    painted_order.sort_by_key(|&(z, order, _, _)| (z, order));

    for &(_, _, box_id, clip) in painted_order.iter().rev() {
        let b = tree.get(box_id);
        if b.style.pointer_events_none || matches!(b.kind, BoxKind::Text(_)) {
            continue;
        }
        // Viewport coordinates vs document coordinates (`position: fixed` is already viewport-relative)
        let (tx, ty) = if b.style.position == Position::Fixed {
            (viewport_x, viewport_y)
        } else {
            (viewport_x + tree.scroll_x, viewport_y + tree.scroll_y)
        };

        if let Some(clip_rect) = clip
            && !clip_rect.contains(tx, ty)
        {
            continue;
        }
        if b.border_box.contains(tx, ty)
            && let Some(node_id) = b.node
        {
            return Some(node_id);
        }
    }
    None
}

/// Alias matching DOM `Document.elementFromPoint(x, y)`.
#[must_use]
pub fn element_from_point(tree: &LayoutTree, x: f32, y: f32) -> Option<NodeId> {
    hit_test(tree, x, y)
}

/// Returns the viewport-relative border-box `Rect` for `node` (DOM `Element.getBoundingClientRect()`).
#[must_use]
pub fn get_bounding_client_rect(tree: &LayoutTree, node: NodeId) -> Option<Rect> {
    let b = tree.box_for_node(node)?;
    if b.style.position == Position::Fixed {
        Some(b.border_box)
    } else {
        Some(Rect::new(
            b.border_box.x - tree.scroll_x,
            b.border_box.y - tree.scroll_y,
            b.border_box.width,
            b.border_box.height,
        ))
    }
}

/// Computes the intersection rectangle and ratio between `target` and `root` (for `IntersectionObserver`).
#[must_use]
pub fn compute_intersection_ratio(target: Rect, root: Rect) -> (bool, Rect, f32) {
    let left = target.x.max(root.x);
    let top = target.y.max(root.y);
    let right = (target.x + target.width).min(root.x + root.width);
    let bottom = (target.y + target.height).min(root.y + root.height);
    if right < left || bottom < top {
        return (false, Rect::default(), 0.0);
    }
    let inter = Rect::new(left, top, right - left, bottom - top);
    let target_area = (target.width * target.height).max(0.0);
    let inter_area = (inter.width * inter.height).max(0.0);
    let ratio = if target_area > 0.0 {
        (inter_area / target_area).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let is_intersecting = inter.width > 0.0 && inter.height > 0.0 || target_area == 0.0;
    (is_intersecting, inter, ratio)
}

fn collect_paint_list(
    tree: &LayoutTree,
    id: BoxId,
    active_clip: Option<Rect>,
    inherited_z: i32,
    seq: &mut usize,
    out: &mut Vec<(i32, usize, BoxId, Option<Rect>)>,
) {
    let b = tree.get(id);
    let my_z = if establishes_stacking_context(b) {
        b.style.z_index.unwrap_or(0)
    } else {
        inherited_z
    };
    let my_order = *seq;
    *seq += 1;
    out.push((my_z, my_order, id, active_clip));

    let next_clip = if b.style.overflow == OverflowMode::Visible {
        active_clip
    } else {
        match active_clip {
            Some(prev) => prev.intersect(b.border_box),
            None => Some(b.border_box),
        }
    };

    // If clipped to empty area, non-fixed descendants inside cannot receive pointer hits
    let clipped_empty = b.style.overflow != OverflowMode::Visible && next_clip.is_none();

    for &cid in &b.children {
        if clipped_empty && tree.get(cid).style.position != Position::Fixed {
            continue;
        }
        let child_clip = if tree.get(cid).style.position == Position::Fixed {
            None
        } else {
            next_clip
        };
        collect_paint_list(tree, cid, child_clip, my_z, seq, out);
    }
}
