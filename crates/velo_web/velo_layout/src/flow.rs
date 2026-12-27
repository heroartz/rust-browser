//! Formatting contexts (BFC, IFC, Flexbox, CSS Grid, Table) and CSS positioning
//! (`relative`, `absolute`, `fixed`, `sticky`) operating on `LayoutTree`.

use crate::box_tree::{
    AlignItems, BoxId, BoxKind, BoxSizing, ClearSide, DisplayMode, FlexDirection, FlexWrap,
    FloatSide, JustifyContent, LayoutStyle, LayoutTree, OverflowMode, Rect, TrackSize,
};
use crate::text::{TextShaper, layout_inline_text};
use std::collections::HashMap;
use velo_style::Position;

/// Runs full layout over `tree` from `tree.root`, computing `border_box` and `content_box`
/// coordinates for every box.
pub fn run_layout(tree: &mut LayoutTree, shaper: &dyn TextShaper) {
    let Some(root) = tree.root else {
        return;
    };
    let viewport = tree.viewport;
    layout_box(tree, root, viewport, viewport, shaper);
}

fn layout_box(
    tree: &mut LayoutTree,
    id: BoxId,
    containing: Rect,
    positioned_cb: Rect,
    shaper: &dyn TextShaper,
) {
    let kind = tree.get(id).kind.clone();
    if let BoxKind::Text(text) = kind {
        layout_text_box(tree, id, containing, &text, shaper);
        return;
    }

    let style = tree.get(id).style.clone();
    let (content_w, border_w) = resolve_horizontal_size(&style, containing.width);
    let pad_l = style.padding.left + style.border.left;
    let pad_t = style.padding.top + style.border.top;
    let pad_r = style.padding.right + style.border.right;
    let pad_b = style.padding.bottom + style.border.bottom;

    let origin_x = containing.x + style.margin.left;
    let origin_y = containing.y + style.margin.top;

    let initial_content_h = resolve_explicit_content_height(&style, content_w, containing.height);
    let content_rect = Rect::new(
        origin_x + pad_l,
        origin_y + pad_t,
        content_w,
        initial_content_h.unwrap_or(0.0),
    );
    let border_rect = Rect::new(
        origin_x,
        origin_y,
        border_w,
        initial_content_h.unwrap_or(0.0) + pad_t + pad_b,
    );

    {
        let b = tree.get_mut(id);
        b.border_box = border_rect;
        b.content_box = content_rect;
    }

    let next_positioned_cb = if style.position == Position::Static {
        positioned_cb
    } else {
        border_rect
    };

    let auto_content_h = match style.display {
        DisplayMode::Flex | DisplayMode::InlineFlex => {
            layout_flex_children(tree, id, content_rect, next_positioned_cb, shaper)
        }
        DisplayMode::Grid | DisplayMode::InlineGrid => {
            layout_grid_children(tree, id, content_rect, next_positioned_cb, shaper)
        }
        DisplayMode::Table => {
            layout_table_children(tree, id, content_rect, next_positioned_cb, shaper)
        }
        _ => layout_block_children(tree, id, content_rect, next_positioned_cb, shaper),
    };

    let final_content_h = clamp_dim(
        initial_content_h.unwrap_or(auto_content_h),
        style.min_height,
        style.max_height,
    );
    let final_border_h = final_content_h + pad_t + pad_b;
    let final_border_w = content_w + pad_l + pad_r;

    {
        let b = tree.get_mut(id);
        b.content_box.height = final_content_h;
        b.border_box.width = final_border_w;
        b.border_box.height = final_border_h;
    }

    // Re-resolve positioned children (`absolute` / `fixed`) now that our final border_box is known
    let updated_cb = if style.position == Position::Static {
        positioned_cb
    } else {
        tree.get(id).border_box
    };
    layout_out_of_flow_children(tree, id, updated_cb, shaper);

    // Apply `relative` or `sticky` offset shifts to this box and its subtree
    apply_relative_or_sticky_offset(tree, id, containing);
}

fn layout_text_box(
    tree: &mut LayoutTree,
    id: BoxId,
    containing: Rect,
    text: &str,
    shaper: &dyn TextShaper,
) {
    let style = tree.get(id).style.clone();
    let parent_clips = tree
        .get(id)
        .parent
        .is_some_and(|p| !matches!(tree.get(p).style.overflow, OverflowMode::Visible));
    let lines = layout_inline_text(
        text,
        containing.width,
        style.font_size,
        style.font_weight,
        style.line_height,
        style.white_space,
        style.text_overflow,
        parent_clips,
        shaper,
    );
    let max_w = lines.iter().map(|l| l.width).fold(0.0_f32, f32::max);
    let total_h = lines.last().map_or(0.0, |l| l.y + l.height);
    let rect = Rect::new(containing.x, containing.y, max_w, total_h);
    let b = tree.get_mut(id);
    b.border_box = rect;
    b.content_box = rect;
    b.text_lines = lines;
}

fn resolve_horizontal_size(style: &LayoutStyle, containing_width: f32) -> (f32, f32) {
    let pad_border_h = style.padding.horizontal() + style.border.horizontal();
    let raw_content_w = if let Some(w) = style.width {
        match style.box_sizing {
            BoxSizing::ContentBox => w,
            BoxSizing::BorderBox => (w - pad_border_h).max(0.0),
        }
    } else if let (Some(h), Some(ratio)) = (style.height, style.aspect_ratio) {
        let ch = match style.box_sizing {
            BoxSizing::ContentBox => h,
            BoxSizing::BorderBox => {
                (h - style.padding.vertical() - style.border.vertical()).max(0.0)
            }
        };
        ch * ratio
    } else {
        (containing_width - style.margin.horizontal() - pad_border_h).max(0.0)
    };
    let content_w = clamp_dim(raw_content_w, style.min_width, style.max_width).max(0.0);
    (content_w, content_w + pad_border_h)
}

fn resolve_explicit_content_height(
    style: &LayoutStyle,
    content_w: f32,
    _containing_h: f32,
) -> Option<f32> {
    let pad_border_v = style.padding.vertical() + style.border.vertical();
    if let Some(h) = style.height {
        let ch = match style.box_sizing {
            BoxSizing::ContentBox => h,
            BoxSizing::BorderBox => (h - pad_border_v).max(0.0),
        };
        return Some(clamp_dim(ch, style.min_height, style.max_height).max(0.0));
    }
    if let Some(ratio) = style.aspect_ratio {
        return Some(clamp_dim(content_w / ratio, style.min_height, style.max_height).max(0.0));
    }
    None
}

fn clamp_dim(val: f32, min_v: Option<f32>, max_v: Option<f32>) -> f32 {
    let mut v = val;
    if let Some(mx) = max_v {
        v = v.min(mx);
    }
    if let Some(mn) = min_v {
        v = v.max(mn);
    }
    v
}

/// Collapses two adjacent vertical CSS margins (`prev_bottom`, `next_top`).
#[must_use]
pub fn collapse_margins(a: f32, b: f32) -> f32 {
    if a >= 0.0 && b >= 0.0 {
        a.max(b)
    } else if a <= 0.0 && b <= 0.0 {
        a.min(b)
    } else {
        a + b
    }
}

#[derive(Default)]
struct FloatTracker {
    left: Vec<Rect>,
    right: Vec<Rect>,
}

impl FloatTracker {
    fn clear_y(&self, clear: ClearSide, current_y: f32) -> f32 {
        let mut y = current_y;
        if matches!(clear, ClearSide::Left | ClearSide::Both) {
            for r in &self.left {
                y = y.max(r.bottom());
            }
        }
        if matches!(clear, ClearSide::Right | ClearSide::Both) {
            for r in &self.right {
                y = y.max(r.bottom());
            }
        }
        y
    }

    fn available_span(&self, y: f32, container: Rect) -> (f32, f32) {
        let mut left_edge = container.x;
        let mut right_edge = container.right();
        for r in &self.left {
            if y >= r.y && y < r.bottom() {
                left_edge = left_edge.max(r.right());
            }
        }
        for r in &self.right {
            if y >= r.y && y < r.bottom() {
                right_edge = right_edge.min(r.x);
            }
        }
        (left_edge, (right_edge - left_edge).max(0.0))
    }

    fn max_bottom(&self) -> f32 {
        self.left
            .iter()
            .chain(self.right.iter())
            .map(|r| r.bottom())
            .fold(0.0_f32, f32::max)
    }
}

fn is_out_of_flow(style: &LayoutStyle) -> bool {
    matches!(style.position, Position::Absolute | Position::Fixed)
}

fn is_inline_level(style: &LayoutStyle, kind: &BoxKind) -> bool {
    matches!(kind, BoxKind::Text(_))
        || matches!(
            style.display,
            DisplayMode::Inline
                | DisplayMode::InlineBlock
                | DisplayMode::InlineFlex
                | DisplayMode::InlineGrid
        )
}

fn layout_block_children(
    tree: &mut LayoutTree,
    parent_id: BoxId,
    content_rect: Rect,
    positioned_cb: Rect,
    shaper: &dyn TextShaper,
) -> f32 {
    let children = tree.get(parent_id).children.clone();
    let mut cursor_y = content_rect.y;
    let mut prev_bottom_margin: Option<f32> = None;
    let mut floats = FloatTracker::default();
    let mut inline_x = content_rect.x;
    let mut inline_row_h = 0.0_f32;
    let mut in_inline_run = false;

    for child_id in children {
        let child_style = tree.get(child_id).style.clone();
        let child_kind = tree.get(child_id).kind.clone();
        if is_out_of_flow(&child_style) {
            continue;
        }

        // Floated boxes (`float: left | right`)
        if child_style.float != FloatSide::None {
            if in_inline_run {
                cursor_y += inline_row_h;
                inline_x = content_rect.x;
                inline_row_h = 0.0;
                in_inline_run = false;
            }
            let fy = floats.clear_y(child_style.clear, cursor_y);
            let (avail_l, avail_w) = floats.available_span(fy, content_rect);
            let probe = Rect::new(avail_l, fy, avail_w, content_rect.height);
            layout_box(tree, child_id, probe, positioned_cb, shaper);
            let bw = tree.get(child_id).border_box.width;
            let bh = tree.get(child_id).border_box.height;
            let outer_w = bw + child_style.margin.horizontal();
            let outer_h = bh + child_style.margin.vertical();
            let target_x = match child_style.float {
                FloatSide::Left => avail_l + child_style.margin.left,
                FloatSide::Right => (avail_l + avail_w - outer_w) + child_style.margin.left,
                FloatSide::None => avail_l,
            };
            let dx = target_x - tree.get(child_id).border_box.x;
            let dy = (fy + child_style.margin.top) - tree.get(child_id).border_box.y;
            shift_subtree(tree, child_id, dx, dy);
            let float_rect = Rect::new(target_x - child_style.margin.left, fy, outer_w, outer_h);
            if child_style.float == FloatSide::Left {
                floats.left.push(float_rect);
            } else {
                floats.right.push(float_rect);
            }
            continue;
        }

        // Inline formatting run (text, inline, inline-block)
        if is_inline_level(&child_style, &child_kind) {
            if !in_inline_run {
                if let Some(pm) = prev_bottom_margin.take() {
                    cursor_y += pm;
                }
                let (avail_l, _) = floats.available_span(cursor_y, content_rect);
                inline_x = avail_l;
                inline_row_h = 0.0;
                in_inline_run = true;
            }
            let remaining_w = (content_rect.right() - inline_x).max(0.0);
            let avail = Rect::new(inline_x, cursor_y, remaining_w, content_rect.height);
            layout_box(tree, child_id, avail, positioned_cb, shaper);
            let bw = tree.get(child_id).border_box.width + child_style.margin.horizontal();
            if inline_x > content_rect.x && inline_x + bw > content_rect.right() {
                cursor_y += inline_row_h;
                inline_x = content_rect.x;
                inline_row_h = 0.0;
                let wrapped_avail =
                    Rect::new(inline_x, cursor_y, content_rect.width, content_rect.height);
                layout_box(tree, child_id, wrapped_avail, positioned_cb, shaper);
            }
            let final_bw = tree.get(child_id).border_box.width + child_style.margin.horizontal();
            let final_bh = tree.get(child_id).border_box.height + child_style.margin.vertical();
            inline_x += final_bw;
            inline_row_h = inline_row_h.max(final_bh);
            continue;
        }

        // Flush any open inline run before a block box
        if in_inline_run {
            cursor_y += inline_row_h;
            inline_x = content_rect.x;
            inline_row_h = 0.0;
            in_inline_run = false;
        }

        // Apply `clear: left | right | both`
        cursor_y = floats.clear_y(child_style.clear, cursor_y);

        // Vertical margin collapsing between adjacent in-flow block siblings
        let top_m = child_style.margin.top;
        let collapsed_offset = match prev_bottom_margin {
            Some(prev_b) => collapse_margins(prev_b, top_m) - top_m,
            None => 0.0,
        };
        cursor_y += collapsed_offset;

        let child_cb = Rect::new(
            content_rect.x,
            cursor_y,
            content_rect.width,
            content_rect.height,
        );
        layout_box(tree, child_id, child_cb, positioned_cb, shaper);
        let child_border = tree.get(child_id).border_box;
        cursor_y = child_border.bottom();
        prev_bottom_margin = Some(child_style.margin.bottom);
    }

    if in_inline_run {
        cursor_y += inline_row_h;
    } else if let Some(pm) = prev_bottom_margin {
        cursor_y += pm;
    }

    // Expand container height to contain floats when it establishes a BFC (`overflow != visible` or root)
    let parent_style = &tree.get(parent_id).style;
    let encloses_floats =
        tree.get(parent_id).parent.is_none() || parent_style.overflow != OverflowMode::Visible;
    if encloses_floats {
        cursor_y = cursor_y.max(floats.max_bottom());
    }

    (cursor_y - content_rect.y).max(0.0)
}

fn layout_flex_children(
    tree: &mut LayoutTree,
    parent_id: BoxId,
    content_rect: Rect,
    positioned_cb: Rect,
    shaper: &dyn TextShaper,
) -> f32 {
    let pstyle = tree.get(parent_id).style.clone();
    let is_row = matches!(
        pstyle.flex_direction,
        FlexDirection::Row | FlexDirection::RowReverse
    );
    let is_reverse = matches!(
        pstyle.flex_direction,
        FlexDirection::RowReverse | FlexDirection::ColumnReverse
    );
    let main_gap = if is_row {
        pstyle.column_gap
    } else {
        pstyle.row_gap
    };
    let cross_gap = if is_row {
        pstyle.row_gap
    } else {
        pstyle.column_gap
    };
    let container_main = if is_row {
        content_rect.width
    } else {
        pstyle.height.unwrap_or(content_rect.height)
    };

    let mut items: Vec<BoxId> = tree
        .get(parent_id)
        .children
        .iter()
        .copied()
        .filter(|&cid| !is_out_of_flow(&tree.get(cid).style))
        .collect();
    items.sort_by_key(|&cid| tree.get(cid).style.order);
    if is_reverse {
        items.reverse();
    }
    if items.is_empty() {
        return 0.0;
    }

    // Measure hypothetical main sizes
    let mut base_main: Vec<f32> = Vec::with_capacity(items.len());
    for &cid in &items {
        let st = tree.get(cid).style.clone();
        let pad_b_main = if is_row {
            st.padding.horizontal() + st.border.horizontal()
        } else {
            st.padding.vertical() + st.border.vertical()
        };
        let explicit = st.flex_basis.or(if is_row { st.width } else { st.height });
        let hyp = if let Some(b) = explicit {
            match st.box_sizing {
                BoxSizing::ContentBox => b + pad_b_main,
                BoxSizing::BorderBox => b,
            }
        } else {
            layout_box(tree, cid, content_rect, positioned_cb, shaper);
            let bb = tree.get(cid).border_box;
            if is_row { bb.width } else { bb.height }
        };
        base_main.push(hyp.max(0.0));
    }

    // Partition into flex lines
    let mut lines: Vec<Vec<usize>> = Vec::new();
    let mut current_line: Vec<usize> = Vec::new();
    let mut line_used = 0.0_f32;
    for idx in 0..items.len() {
        let st = &tree.get(items[idx]).style;
        let margin_main = if is_row {
            st.margin.horizontal()
        } else {
            st.margin.vertical()
        };
        let item_outer = base_main[idx] + margin_main;
        let gap_add = if current_line.is_empty() {
            0.0
        } else {
            main_gap
        };
        if pstyle.flex_wrap == FlexWrap::Wrap
            && !current_line.is_empty()
            && container_main > 0.0
            && line_used + gap_add + item_outer > container_main
        {
            lines.push(current_line);
            current_line = vec![idx];
            line_used = item_outer;
        } else {
            current_line.push(idx);
            line_used += gap_add + item_outer;
        }
    }
    if !current_line.is_empty() {
        lines.push(current_line);
    }

    let mut cross_cursor = 0.0_f32;
    let mut max_main_used = 0.0_f32;

    for (line_idx, line) in lines.iter().enumerate() {
        if line_idx > 0 {
            cross_cursor += cross_gap;
        }
        let n = line.len();
        let gaps_total = main_gap * (n.saturating_sub(1) as f32);
        let sum_outer: f32 = line
            .iter()
            .map(|&i| {
                let st = &tree.get(items[i]).style;
                let mm = if is_row {
                    st.margin.horizontal()
                } else {
                    st.margin.vertical()
                };
                base_main[i] + mm
            })
            .sum();

        let free = if container_main > 0.0 {
            container_main - sum_outer - gaps_total
        } else {
            0.0
        };

        let total_grow: f32 = line
            .iter()
            .map(|&i| tree.get(items[i]).style.flex_grow)
            .sum();
        let total_shrink_scaled: f32 = line
            .iter()
            .map(|&i| tree.get(items[i]).style.flex_shrink * base_main[i].max(1.0))
            .sum();

        let mut resolved_main: Vec<f32> = Vec::with_capacity(n);
        for &i in line {
            let st = &tree.get(items[i]).style;
            let mut sz = base_main[i];
            if free > 0.0 && total_grow > 0.0 {
                sz += free * (st.flex_grow / total_grow);
            } else if free < 0.0 && total_shrink_scaled > 0.0 {
                let weight = st.flex_shrink * base_main[i].max(1.0);
                sz = (sz + free * (weight / total_shrink_scaled)).max(0.0);
            }
            resolved_main.push(sz);
        }

        // First layout pass to know cross sizes
        let mut line_cross = 0.0_f32;
        for (k, &i) in line.iter().enumerate() {
            let cid = items[i];
            let st = tree.get(cid).style.clone();
            let saved_w = st.width;
            let saved_h = st.height;
            let saved_bs = st.box_sizing;
            {
                let b = tree.get_mut(cid);
                b.style.box_sizing = BoxSizing::BorderBox;
                if is_row {
                    b.style.width = Some(resolved_main[k]);
                } else {
                    b.style.height = Some(resolved_main[k]);
                }
            }
            layout_box(tree, cid, content_rect, positioned_cb, shaper);
            {
                let b = tree.get_mut(cid);
                b.style.width = saved_w;
                b.style.height = saved_h;
                b.style.box_sizing = saved_bs;
            }
            let bb = tree.get(cid).border_box;
            let item_cross = if is_row {
                bb.height + st.margin.vertical()
            } else {
                bb.width + st.margin.horizontal()
            };
            line_cross = line_cross.max(item_cross);
        }

        if lines.len() == 1 {
            let explicit_cross = if is_row {
                pstyle.height
            } else {
                Some(content_rect.width)
            };
            if let Some(ec) = explicit_cross {
                line_cross = line_cross.max(ec);
            }
        }

        // Compute justify-content starting offset and extra spacing
        let used_main: f32 = line
            .iter()
            .enumerate()
            .map(|(k, &i)| {
                let st = &tree.get(items[i]).style;
                let mm = if is_row {
                    st.margin.horizontal()
                } else {
                    st.margin.vertical()
                };
                resolved_main[k] + mm
            })
            .sum::<f32>()
            + gaps_total;
        let leftover = (container_main - used_main).max(0.0);
        let (mut main_cursor, extra_step) = match pstyle.justify_content {
            JustifyContent::FlexStart => (0.0, 0.0),
            JustifyContent::FlexEnd => (leftover, 0.0),
            JustifyContent::Center => (leftover * 0.5, 0.0),
            JustifyContent::SpaceBetween => {
                if n > 1 {
                    (0.0, leftover / ((n - 1) as f32))
                } else {
                    (0.0, 0.0)
                }
            }
            JustifyContent::SpaceAround => {
                let step = leftover / (n as f32);
                (step * 0.5, step)
            }
            JustifyContent::SpaceEvenly => {
                let step = leftover / ((n + 1) as f32);
                (step, step)
            }
        };

        for (k, &i) in line.iter().enumerate() {
            let cid = items[i];
            let st = tree.get(cid).style.clone();
            let align = st.align_self.unwrap_or(pstyle.align_items);
            let bb = tree.get(cid).border_box;
            let item_cross_margin = if is_row {
                st.margin.vertical()
            } else {
                st.margin.horizontal()
            };
            let mut item_cross = if is_row { bb.height } else { bb.width };
            if align == AlignItems::Stretch {
                let target_cross = (line_cross - item_cross_margin).max(0.0);
                if (is_row && st.height.is_none()) || (!is_row && st.width.is_none()) {
                    item_cross = target_cross;
                    let b = tree.get_mut(cid);
                    if is_row {
                        b.border_box.height = target_cross;
                        b.content_box.height =
                            (target_cross - st.padding.vertical() - st.border.vertical()).max(0.0);
                    } else {
                        b.border_box.width = target_cross;
                        b.content_box.width =
                            (target_cross - st.padding.horizontal() - st.border.horizontal())
                                .max(0.0);
                    }
                }
            }
            let cross_offset = match align {
                AlignItems::FlexStart | AlignItems::Stretch => 0.0,
                AlignItems::FlexEnd => (line_cross - item_cross - item_cross_margin).max(0.0),
                AlignItems::Center => {
                    ((line_cross - item_cross - item_cross_margin) * 0.5).max(0.0)
                }
            };

            let (target_x, target_y) = if is_row {
                (
                    content_rect.x + main_cursor + st.margin.left,
                    content_rect.y + cross_cursor + cross_offset + st.margin.top,
                )
            } else {
                (
                    content_rect.x + cross_cursor + cross_offset + st.margin.left,
                    content_rect.y + main_cursor + st.margin.top,
                )
            };
            let cur_bb = tree.get(cid).border_box;
            shift_subtree(tree, cid, target_x - cur_bb.x, target_y - cur_bb.y);

            let mm = if is_row {
                st.margin.horizontal()
            } else {
                st.margin.vertical()
            };
            main_cursor += resolved_main[k] + mm + main_gap + extra_step;
        }

        max_main_used = max_main_used.max(used_main);
        cross_cursor += line_cross;
    }

    if is_row { cross_cursor } else { max_main_used }
}

fn layout_grid_children(
    tree: &mut LayoutTree,
    parent_id: BoxId,
    content_rect: Rect,
    positioned_cb: Rect,
    shaper: &dyn TextShaper,
) -> f32 {
    let pstyle = tree.get(parent_id).style.clone();
    let items: Vec<BoxId> = tree
        .get(parent_id)
        .children
        .iter()
        .copied()
        .filter(|&cid| !is_out_of_flow(&tree.get(cid).style))
        .collect();
    if items.is_empty() {
        return 0.0;
    }

    // Build area lookup table from `grid-template-areas`
    let area_rects = compute_named_area_rects(&pstyle.grid_template_areas);
    let area_cols = pstyle
        .grid_template_areas
        .iter()
        .map(Vec::len)
        .max()
        .unwrap_or(0);
    let area_rows = pstyle.grid_template_areas.len();

    let num_cols = pstyle.grid_template_columns.len().max(area_cols).max(1);
    let col_widths = resolve_tracks(
        &pstyle.grid_template_columns,
        num_cols,
        content_rect.width,
        pstyle.column_gap,
    );

    // Place every item onto `(row, col, row_span, col_span)`
    let mut occupied: Vec<Vec<bool>> = Vec::new();
    let mut placements: Vec<(BoxId, usize, usize, usize, usize)> = Vec::with_capacity(items.len());

    for &cid in &items {
        let gp = tree.get(cid).style.grid_placement.clone();
        let (r, c, rs, cs) = if let Some(ref area_name) = gp.area
            && let Some(&(r0, c0, r_span, c_span)) = area_rects.get(area_name)
        {
            (r0, c0, r_span, c_span)
        } else if let (Some(r0), Some(c0)) = (gp.row_start, gp.col_start) {
            (r0, c0, gp.row_span.max(1), gp.col_span.max(1).min(num_cols))
        } else {
            let span_c = gp.col_span.max(1).min(num_cols);
            let span_r = gp.row_span.max(1);
            find_first_free_grid_cell(
                &occupied,
                num_cols,
                gp.row_start,
                gp.col_start,
                span_r,
                span_c,
            )
        };
        mark_grid_occupied(&mut occupied, num_cols, r, c, rs, cs);
        placements.push((cid, r, c, rs, cs));
    }

    let num_rows = occupied
        .len()
        .max(pstyle.grid_template_rows.len())
        .max(area_rows)
        .max(1);

    // Precompute column X offsets
    let mut col_x = vec![0.0_f32; num_cols];
    let mut cx = content_rect.x;
    for (idx, &w) in col_widths.iter().enumerate() {
        col_x[idx] = cx;
        cx += w + pstyle.column_gap;
    }

    // Lay out items inside their spanned column widths to determine intrinsic row heights
    let mut row_heights = vec![0.0_f32; num_rows];
    for (r_idx, track) in pstyle.grid_template_rows.iter().enumerate().take(num_rows) {
        if let TrackSize::Px(px) = track {
            row_heights[r_idx] = *px;
        } else if let TrackSize::MinMax(lo, _) = track
            && let TrackSize::Px(px) = lo.as_ref()
        {
            row_heights[r_idx] = *px;
        }
    }

    for &(cid, r, c, rs, cs) in &placements {
        let cell_w = span_extent(&col_widths, c, cs, pstyle.column_gap);
        let cell_cb = Rect::new(col_x[c], content_rect.y, cell_w, content_rect.height);
        layout_box(tree, cid, cell_cb, positioned_cb, shaper);
        let st = &tree.get(cid).style;
        let item_h = tree.get(cid).border_box.height + st.margin.vertical();
        if rs == 1 {
            row_heights[r] = row_heights[r].max(item_h);
        } else {
            let per_row = (item_h - pstyle.row_gap * ((rs - 1) as f32)).max(0.0) / (rs as f32);
            for rh in row_heights.iter_mut().skip(r).take(rs) {
                *rh = rh.max(per_row);
            }
        }
    }

    // Apply explicit `fr` row tracks if container has explicit height
    if let Some(ch) = pstyle.height {
        let resolved_rows =
            resolve_tracks(&pstyle.grid_template_rows, num_rows, ch, pstyle.row_gap);
        for (i, h) in resolved_rows.into_iter().enumerate() {
            row_heights[i] = row_heights[i].max(h);
        }
    }

    // Precompute row Y offsets
    let mut row_y = vec![0.0_f32; num_rows];
    let mut ry = content_rect.y;
    for (idx, &h) in row_heights.iter().enumerate() {
        row_y[idx] = ry;
        ry += h + pstyle.row_gap;
    }

    // Position every grid item into its cell rect
    for &(cid, r, c, rs, cs) in &placements {
        let cell_w = span_extent(&col_widths, c, cs, pstyle.column_gap);
        let cell_h = span_extent(&row_heights, r, rs, pstyle.row_gap);
        let st = tree.get(cid).style.clone();
        let target_x = col_x[c] + st.margin.left;
        let target_y = row_y[r] + st.margin.top;
        let cur = tree.get(cid).border_box;
        shift_subtree(tree, cid, target_x - cur.x, target_y - cur.y);

        // Stretch border_box to cell when no explicit width/height was given
        let b = tree.get_mut(cid);
        if st.width.is_none() {
            let bw = (cell_w - st.margin.horizontal()).max(0.0);
            b.border_box.width = bw;
            b.content_box.width = (bw - st.padding.horizontal() - st.border.horizontal()).max(0.0);
        }
        if st.height.is_none() {
            let bh = (cell_h - st.margin.vertical()).max(0.0);
            b.border_box.height = bh;
            b.content_box.height = (bh - st.padding.vertical() - st.border.vertical()).max(0.0);
        }
    }

    let total_h: f32 =
        row_heights.iter().sum::<f32>() + pstyle.row_gap * (num_rows.saturating_sub(1) as f32);
    total_h.max(0.0)
}

fn resolve_tracks(tracks: &[TrackSize], count: usize, total_space: f32, gap: f32) -> Vec<f32> {
    let available = (total_space - gap * (count.saturating_sub(1) as f32)).max(0.0);
    let mut sizes = vec![0.0_f32; count];
    let mut fr_weights = vec![0.0_f32; count];
    let mut max_caps: Vec<Option<f32>> = vec![None; count];

    let mut min_bounds = vec![0.0_f32; count];
    for i in 0..count {
        let track = tracks.get(i).unwrap_or(&TrackSize::Fr(1.0));
        match track {
            TrackSize::Px(px) => sizes[i] = *px,
            TrackSize::Percent(pct) => sizes[i] = available * (*pct / 100.0),
            TrackSize::Fr(w) => fr_weights[i] = *w,
            TrackSize::Auto => fr_weights[i] = 1.0,
            TrackSize::MinMax(lo, hi) => {
                min_bounds[i] = match lo.as_ref() {
                    TrackSize::Px(px) => *px,
                    TrackSize::Percent(pct) => available * (*pct / 100.0),
                    _ => 0.0,
                };
                match hi.as_ref() {
                    TrackSize::Fr(w) => fr_weights[i] = *w,
                    TrackSize::Px(px) => {
                        fr_weights[i] = 1.0;
                        max_caps[i] = Some(*px);
                    }
                    TrackSize::Percent(pct) => {
                        fr_weights[i] = 1.0;
                        max_caps[i] = Some(available * (*pct / 100.0));
                    }
                    _ => fr_weights[i] = 1.0,
                }
            }
        }
    }

    // CSS Grid §11.7: distribute remaining space after fixed (non-fr) tracks,
    // honoring each flexible track's `min` floor and optional `max` cap.
    let mut frozen: Vec<bool> = (0..count).map(|i| fr_weights[i] == 0.0).collect();
    for _ in 0..count {
        let fixed_used: f32 = (0..count).filter(|&i| frozen[i]).map(|i| sizes[i]).sum();
        let remaining = (available - fixed_used).max(0.0);
        let total_fr: f32 = (0..count)
            .filter(|&i| !frozen[i])
            .map(|i| fr_weights[i])
            .sum();
        if total_fr <= 0.0 {
            break;
        }
        let mut clamped_any = false;
        for i in 0..count {
            if frozen[i] {
                continue;
            }
            let share = remaining * (fr_weights[i] / total_fr);
            if share < min_bounds[i] {
                sizes[i] = min_bounds[i];
                frozen[i] = true;
                clamped_any = true;
            } else if let Some(cap) = max_caps[i]
                && share > cap
            {
                sizes[i] = cap.max(min_bounds[i]);
                frozen[i] = true;
                clamped_any = true;
            } else {
                sizes[i] = share;
            }
        }
        if !clamped_any {
            break;
        }
    }
    sizes
}

fn span_extent(tracks: &[f32], start: usize, span: usize, gap: f32) -> f32 {
    let end = (start + span).min(tracks.len());
    let sum: f32 = tracks[start..end].iter().sum();
    let gaps = gap * (end.saturating_sub(start + 1) as f32);
    sum + gaps
}

fn compute_named_area_rects(
    areas: &[Vec<String>],
) -> HashMap<String, (usize, usize, usize, usize)> {
    let mut bounds: HashMap<String, (usize, usize, usize, usize)> = HashMap::new();
    for (r, row) in areas.iter().enumerate() {
        for (c, name) in row.iter().enumerate() {
            if name == "." {
                continue;
            }
            bounds
                .entry(name.clone())
                .and_modify(|(r0, c0, r1, c1)| {
                    *r0 = (*r0).min(r);
                    *c0 = (*c0).min(c);
                    *r1 = (*r1).max(r);
                    *c1 = (*c1).max(c);
                })
                .or_insert((r, c, r, c));
        }
    }
    bounds
        .into_iter()
        .map(|(k, (r0, c0, r1, c1))| (k, (r0, c0, r1 - r0 + 1, c1 - c0 + 1)))
        .collect()
}

fn find_first_free_grid_cell(
    occupied: &[Vec<bool>],
    num_cols: usize,
    fixed_row: Option<usize>,
    fixed_col: Option<usize>,
    row_span: usize,
    col_span: usize,
) -> (usize, usize, usize, usize) {
    let start_r = fixed_row.unwrap_or(0);
    for r in start_r..256 {
        let c_range = match fixed_col {
            Some(c) => c..=c.min(num_cols.saturating_sub(1)),
            None => 0..=num_cols.saturating_sub(col_span),
        };
        for c in c_range {
            let mut free = true;
            for dr in 0..row_span {
                for dc in 0..col_span {
                    if occupied
                        .get(r + dr)
                        .and_then(|row| row.get(c + dc))
                        .copied()
                        .unwrap_or(false)
                    {
                        free = false;
                        break;
                    }
                }
                if !free {
                    break;
                }
            }
            if free {
                return (r, c, row_span, col_span);
            }
        }
    }
    (occupied.len(), 0, row_span, col_span)
}

fn mark_grid_occupied(
    occupied: &mut Vec<Vec<bool>>,
    num_cols: usize,
    r: usize,
    c: usize,
    rs: usize,
    cs: usize,
) {
    while occupied.len() < r + rs {
        occupied.push(vec![false; num_cols]);
    }
    for row in occupied.iter_mut().skip(r).take(rs) {
        for cell in row.iter_mut().skip(c).take(cs) {
            *cell = true;
        }
    }
}

fn layout_table_children(
    tree: &mut LayoutTree,
    parent_id: BoxId,
    content_rect: Rect,
    positioned_cb: Rect,
    shaper: &dyn TextShaper,
) -> f32 {
    let children = tree.get(parent_id).children.clone();
    let mut rows: Vec<(Option<BoxId>, Vec<BoxId>)> = Vec::new();
    let mut loose_cells: Vec<BoxId> = Vec::new();

    for cid in children {
        match tree.get(cid).style.display {
            DisplayMode::TableRow => {
                if !loose_cells.is_empty() {
                    rows.push((None, std::mem::take(&mut loose_cells)));
                }
                let cells = tree.get(cid).children.clone();
                rows.push((Some(cid), cells));
            }
            DisplayMode::TableCell => loose_cells.push(cid),
            _ => {}
        }
    }
    if !loose_cells.is_empty() {
        rows.push((None, loose_cells));
    }
    if rows.is_empty() {
        return 0.0;
    }

    let num_cols = rows
        .iter()
        .map(|(_, cells)| cells.iter().map(|&c| tree.get(c).colspan).sum::<usize>())
        .max()
        .unwrap_or(1)
        .max(1);
    let col_w = content_rect.width / (num_cols as f32);

    let mut cursor_y = content_rect.y;
    for (row_box_id, cells) in rows {
        let mut cursor_x = content_rect.x;
        let mut row_h = 0.0_f32;

        for &cell_id in &cells {
            let span = tree.get(cell_id).colspan;
            let cell_w = col_w * (span as f32);
            let cell_cb = Rect::new(cursor_x, cursor_y, cell_w, content_rect.height);
            layout_box(tree, cell_id, cell_cb, positioned_cb, shaper);
            let b = tree.get_mut(cell_id);
            b.border_box.width = cell_w;
            let pad_h = b.style.padding.horizontal() + b.style.border.horizontal();
            b.content_box.width = (cell_w - pad_h).max(0.0);
            row_h = row_h.max(b.border_box.height);
            cursor_x += cell_w;
        }

        // Equalize heights across all cells in this row
        for &cell_id in &cells {
            let b = tree.get_mut(cell_id);
            b.border_box.height = row_h;
            let pad_v = b.style.padding.vertical() + b.style.border.vertical();
            b.content_box.height = (row_h - pad_v).max(0.0);
        }

        if let Some(rid) = row_box_id {
            let rb = tree.get_mut(rid);
            rb.border_box = Rect::new(content_rect.x, cursor_y, content_rect.width, row_h);
            rb.content_box = rb.border_box;
        }
        cursor_y += row_h;
    }

    (cursor_y - content_rect.y).max(0.0)
}

fn layout_out_of_flow_children(
    tree: &mut LayoutTree,
    parent_id: BoxId,
    positioned_cb: Rect,
    shaper: &dyn TextShaper,
) {
    let children = tree.get(parent_id).children.clone();
    let viewport = tree.viewport;

    for cid in children {
        let style = tree.get(cid).style.clone();
        if !is_out_of_flow(&style) {
            continue;
        }
        let cb = if style.position == Position::Fixed {
            Rect::new(0.0, 0.0, viewport.width, viewport.height)
        } else {
            positioned_cb
        };

        layout_box(tree, cid, cb, cb, shaper);
        let bb = tree.get(cid).border_box;

        let target_x = if let Some(l) = style.inset_left {
            cb.x + l + style.margin.left
        } else if let Some(r) = style.inset_right {
            cb.right() - r - bb.width - style.margin.right
        } else {
            cb.x + style.margin.left
        };

        let target_y = if let Some(t) = style.inset_top {
            cb.y + t + style.margin.top
        } else if let Some(b) = style.inset_bottom {
            cb.bottom() - b - bb.height - style.margin.bottom
        } else {
            cb.y + style.margin.top
        };

        shift_subtree(tree, cid, target_x - bb.x, target_y - bb.y);
    }
}

fn apply_relative_or_sticky_offset(tree: &mut LayoutTree, id: BoxId, containing: Rect) {
    let style = tree.get(id).style.clone();
    match style.position {
        Position::Relative => {
            let dx = style
                .inset_left
                .or_else(|| style.inset_right.map(|r| -r))
                .unwrap_or(0.0);
            let dy = style
                .inset_top
                .or_else(|| style.inset_bottom.map(|b| -b))
                .unwrap_or(0.0);
            if dx != 0.0 || dy != 0.0 {
                shift_subtree(tree, id, dx, dy);
            }
        }
        Position::Sticky => {
            let bb = tree.get(id).border_box;
            let mut dx = 0.0_f32;
            let mut dy = 0.0_f32;

            if let Some(top_threshold) = style.inset_top {
                let min_y = tree.scroll_y + top_threshold;
                let max_y = (containing.bottom() - bb.height).max(bb.y);
                let target_y = bb.y.max(min_y).min(max_y);
                dy = target_y - bb.y;
            }
            if let Some(left_threshold) = style.inset_left {
                let min_x = tree.scroll_x + left_threshold;
                let max_x = (containing.right() - bb.width).max(bb.x);
                let target_x = bb.x.max(min_x).min(max_x);
                dx = target_x - bb.x;
            }
            if dx != 0.0 || dy != 0.0 {
                shift_subtree(tree, id, dx, dy);
            }
        }
        _ => {}
    }
}

fn shift_subtree(tree: &mut LayoutTree, id: BoxId, dx: f32, dy: f32) {
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    let children = {
        let b = tree.get_mut(id);
        b.border_box.x += dx;
        b.border_box.y += dy;
        b.content_box.x += dx;
        b.content_box.y += dy;
        b.children.clone()
    };
    for cid in children {
        // Do not shift `position: fixed` descendants when an ancestor moves
        if tree.get(cid).style.position != Position::Fixed {
            shift_subtree(tree, cid, dx, dy);
        }
    }
}
