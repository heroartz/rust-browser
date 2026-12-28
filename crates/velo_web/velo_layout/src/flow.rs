//! Formatting contexts (BFC, IFC, Flexbox, CSS Grid, Table) and CSS positioning
//! (`relative`, `absolute`, `fixed`, `sticky`) operating on `LayoutTree`.

use crate::box_tree::{
    AlignItems, BoxId, BoxKind, BoxSizing, ClearSide, DisplayMode, FlexDirection, FlexWrap,
    FloatSide, JustifyContent, LayoutStyle, LayoutTree, OverflowMode, Rect, TextAlign, TrackSize,
};
use crate::inline::layout_inline_run;
use crate::text::{TextOverflow, TextShaper, WhiteSpace, layout_inline_text};
use std::collections::HashMap;
use velo_style::Position;

/// Runs full layout over `tree` from `tree.root`, computing `border_box` and `content_box`
/// coordinates for every box.
pub fn run_layout(tree: &mut LayoutTree, shaper: &dyn TextShaper) {
    let Some(root) = tree.root else {
        return;
    };
    let viewport = tree.viewport;
    tree.fit_widths.clear();
    resolve_percent_sizes(tree, root, viewport.width, Some(viewport.height));
    layout_box(tree, root, viewport, viewport, shaper);
}

/// Turns the percentage sizes of `id` into pixels of its containing block. A percentage
/// height computes to `auto` while the container height is unknown.
fn resolve_percent_sizes(tree: &mut LayoutTree, id: BoxId, width: f32, height: Option<f32>) {
    let style = &mut tree.get_mut(id).style;
    let p = style.percent;
    if let Some(v) = p.width {
        style.width = Some(v * width);
    }
    if let Some(v) = p.min_width {
        style.min_width = Some(v * width);
    }
    if let Some(v) = p.max_width {
        style.max_width = Some(v * width);
    }
    if let Some(v) = p.height {
        style.height = height.map(|h| v * h);
    }
}

/// Border-box width `id` needs for its content, at most the available width.
pub(crate) fn fit_content_width(
    tree: &mut LayoutTree,
    id: BoxId,
    available: Rect,
    positioned_cb: Rect,
    shaper: &dyn TextShaper,
) -> f32 {
    let key = (id, available.width.to_bits());
    if let Some(&width) = tree.fit_widths.get(&key) {
        return width;
    }
    layout_box(tree, id, available, positioned_cb, shaper);
    let b = tree.get(id);
    let fixed = b.style.width.is_some()
        || (b.style.height.is_some() && b.style.aspect_ratio.is_some())
        || matches!(b.kind, BoxKind::Text(_));
    let width = if fixed {
        b.border_box.width
    } else {
        let edges = b.style.padding.horizontal() + b.style.border.horizontal();
        let content = clamp_dim(
            content_extent(tree, id),
            tree.get(id).style.min_width,
            tree.get(id).style.max_width,
        );
        // Round up so the shrunk box never re-wraps its own last word.
        (content + edges).ceil().min(tree.get(id).border_box.width)
    };
    tree.fit_widths.insert(key, width);
    width
}

/// Widest in-flow content of an already laid-out box.
fn content_extent(tree: &LayoutTree, id: BoxId) -> f32 {
    let b = tree.get(id);
    let mut left = b.content_box.x;
    let mut right = left;
    let mut leftmost = f32::MAX;
    for &cid in &b.children {
        let c = tree.get(cid);
        if is_out_of_flow(&c.style) {
            continue;
        }
        let fills = !matches!(c.kind, BoxKind::Text(_))
            && c.style.width.is_none()
            && c.style.aspect_ratio.is_none()
            && !is_inline_level(&c.style, &c.kind)
            && c.style.float == FloatSide::None
            && !matches!(b.style.display, DisplayMode::Flex | DisplayMode::InlineFlex);
        let child_right = if fills {
            c.content_box.x
                + content_extent(tree, cid)
                + c.style.padding.right
                + c.style.border.right
        } else {
            c.border_box.right()
        };
        leftmost = leftmost.min(c.border_box.x - c.style.margin.left);
        right = right.max(child_right + c.style.margin.right);
    }
    // Centred or right-aligned lines start inside the box; only their own width counts.
    if b.style.text_align != TextAlign::Start && leftmost < f32::MAX {
        left = left.max(leftmost);
    }
    (right - left).max(0.0)
}

/// Lays `id` out with an exact border-box width, leaving its declared style untouched.
pub(crate) fn layout_with_width(
    tree: &mut LayoutTree,
    id: BoxId,
    width: f32,
    containing: Rect,
    positioned_cb: Rect,
    shaper: &dyn TextShaper,
) {
    let style = &mut tree.get_mut(id).style;
    let saved = (style.width, style.box_sizing);
    style.width = Some(width);
    style.box_sizing = BoxSizing::BorderBox;
    layout_box(tree, id, containing, positioned_cb, shaper);
    let style = &mut tree.get_mut(id).style;
    (style.width, style.box_sizing) = saved;
}

pub(crate) fn layout_box(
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

    for child in tree.get(id).children.clone() {
        resolve_percent_sizes(tree, child, content_w, initial_content_h);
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

#[derive(Debug, Clone, Default)]
pub(crate) struct FloatTracker {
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

    pub(crate) fn available_span(&self, y: f32, container: Rect) -> (f32, f32) {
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

    /// Top of the next band below `y` where at least one float has ended.
    pub(crate) fn next_band(&self, y: f32) -> Option<f32> {
        self.left
            .iter()
            .chain(&self.right)
            .filter(|r| y >= r.y && y < r.bottom())
            .map(|r| r.bottom())
            .reduce(f32::min)
    }

    fn max_bottom(&self) -> f32 {
        self.left
            .iter()
            .chain(self.right.iter())
            .map(|r| r.bottom())
            .fold(0.0_f32, f32::max)
    }
}

/// Whether floats inside `id` stay inside it and floats outside cannot reach in.
fn contains_floats(tree: &LayoutTree, id: BoxId) -> bool {
    let b = tree.get(id);
    b.style.overflow != OverflowMode::Visible
        || b.style.float != FloatSide::None
        || is_out_of_flow(&b.style)
        || !matches!(b.style.display, DisplayMode::Block | DisplayMode::Inline)
        || b.parent.is_none_or(|p| {
            !matches!(
                tree.get(p).style.display,
                DisplayMode::Block
                    | DisplayMode::Inline
                    | DisplayMode::InlineBlock
                    | DisplayMode::TableCell
            )
        })
}

pub(crate) fn is_out_of_flow(style: &LayoutStyle) -> bool {
    matches!(style.position, Position::Absolute | Position::Fixed)
}

pub(crate) fn is_inline_level(style: &LayoutStyle, kind: &BoxKind) -> bool {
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
    let outer_floats = contains_floats(tree, parent_id).then(|| std::mem::take(&mut tree.floats));
    let mut run: Vec<BoxId> = Vec::new();
    let align = tree.get(parent_id).style.text_align;
    let ellipsizes = {
        let s = &tree.get(parent_id).style;
        s.text_overflow == TextOverflow::Ellipsis
            && s.white_space == WhiteSpace::NoWrap
            && s.overflow != OverflowMode::Visible
    };

    macro_rules! flush_run {
        () => {
            if !run.is_empty() {
                let children = std::mem::take(&mut run);
                if let Some(pm) = prev_bottom_margin.take() {
                    cursor_y += pm;
                }
                let line = Rect::new(content_rect.x, cursor_y, content_rect.width, 0.0);
                if let ([only], true) = (children.as_slice(), ellipsizes)
                    && matches!(tree.get(*only).kind, BoxKind::Text(_))
                {
                    layout_box(tree, *only, line, positioned_cb, shaper);
                    cursor_y = tree.get(*only).border_box.bottom();
                } else {
                    cursor_y =
                        layout_inline_run(tree, &children, line, align, positioned_cb, shaper);
                }
            }
        };
    }

    for child_id in children {
        let child_style = tree.get(child_id).style.clone();
        let child_kind = tree.get(child_id).kind.clone();
        if is_out_of_flow(&child_style) {
            continue;
        }

        // Floated boxes (`float: left | right`)
        if child_style.float != FloatSide::None {
            flush_run!();
            let mut fy = tree.floats.clear_y(child_style.clear, cursor_y);
            let whole = Rect::new(content_rect.x, fy, content_rect.width, content_rect.height);
            let fit = fit_content_width(tree, child_id, whole, positioned_cb, shaper);
            let (mut avail_l, mut avail_w) = tree.floats.available_span(fy, content_rect);
            // A float that does not fit beside the earlier ones moves below them.
            while fit + child_style.margin.horizontal() > avail_w + 0.5
                && let Some(next) = tree.floats.next_band(fy)
            {
                fy = next;
                (avail_l, avail_w) = tree.floats.available_span(fy, content_rect);
            }
            let probe = Rect::new(avail_l, fy, avail_w, content_rect.height);
            layout_with_width(tree, child_id, fit, probe, positioned_cb, shaper);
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
                tree.floats.left.push(float_rect);
            } else {
                tree.floats.right.push(float_rect);
            }
            continue;
        }

        // Inline formatting run (text, inline, inline-block)
        if is_inline_level(&child_style, &child_kind) {
            run.push(child_id);
            continue;
        }

        // Flush any open inline run before a block box
        flush_run!();

        // Apply `clear: left | right | both`
        cursor_y = tree.floats.clear_y(child_style.clear, cursor_y);

        // Vertical margin collapsing between adjacent in-flow block siblings
        let top_m = child_style.margin.top;
        let collapsed_offset = match prev_bottom_margin {
            Some(prev_b) => collapse_margins(prev_b, top_m) - top_m,
            None => 0.0,
        };
        cursor_y += collapsed_offset;

        // Boxes with their own formatting context sit beside floats instead of under them.
        let (left, width) = if contains_floats(tree, child_id) {
            tree.floats.available_span(cursor_y, content_rect)
        } else {
            (content_rect.x, content_rect.width)
        };
        let child_cb = Rect::new(left, cursor_y, width, content_rect.height);
        if child_style.display == DisplayMode::Table && child_style.width.is_none() {
            let fit = fit_content_width(tree, child_id, child_cb, positioned_cb, shaper);
            layout_with_width(tree, child_id, fit, child_cb, positioned_cb, shaper);
        } else {
            layout_box(tree, child_id, child_cb, positioned_cb, shaper);
        }
        let free = width - tree.get(child_id).border_box.width - child_style.margin.horizontal();
        if free > 0.0 {
            let dx = match child_style.margin_auto {
                (true, true) => free * 0.5,
                (true, false) => free,
                _ => 0.0,
            };
            shift_subtree(tree, child_id, dx, 0.0);
        }
        let child_border = tree.get(child_id).border_box;
        cursor_y = child_border.bottom();
        prev_bottom_margin = Some(child_style.margin.bottom);
    }

    flush_run!();
    if let Some(pm) = prev_bottom_margin {
        cursor_y += pm;
    }

    // A formatting context grows to contain its own floats.
    if let Some(outer) = outer_floats {
        cursor_y = cursor_y.max(tree.floats.max_bottom());
        tree.floats = outer;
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
    // Automatic minimum height: an item in a column never gets shorter than its content,
    // so `flex: 1` (a basis of zero) cannot collapse it. Scrolling items may shrink.
    let mut min_main: Vec<f32> = Vec::with_capacity(items.len());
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
        } else if is_row {
            fit_content_width(tree, cid, content_rect, positioned_cb, shaper)
        } else {
            layout_box(tree, cid, content_rect, positioned_cb, shaper);
            tree.get(cid).border_box.height
        };
        let keeps_content = !is_row && st.height.is_none() && st.overflow == OverflowMode::Visible;
        min_main.push(if !keeps_content {
            0.0
        } else if explicit.is_none() {
            hyp
        } else {
            layout_box(tree, cid, content_rect, positioned_cb, shaper);
            tree.get(cid).border_box.height
        });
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

        // A column with an automatic height still hands out the space `min-height` leaves.
        let container_main = if !is_row && container_main <= 0.0 {
            pstyle
                .min_height
                .filter(|&min| min > sum_outer + gaps_total)
                .unwrap_or(0.0)
        } else {
            container_main
        };

        // Items that would end up below their minimum are fixed there, and the others
        // share what is left. Every round fixes at least one item, so this ends.
        let mut resolved_main: Vec<f32> = line.iter().map(|&i| base_main[i]).collect();
        let mut fixed = vec![false; n];
        loop {
            let taken: f32 = (0..n)
                .filter(|&k| fixed[k])
                .map(|k| resolved_main[k] - base_main[line[k]])
                .sum();
            let free = if container_main > 0.0 {
                container_main - sum_outer - gaps_total - taken
            } else {
                0.0
            };
            let open = || (0..n).filter(|&k| !fixed[k]);
            let style = |k: usize| &tree.get(items[line[k]]).style;
            let shrink_weight = |k: usize| style(k).flex_shrink * base_main[line[k]].max(1.0);
            let total_grow: f32 = open().map(|k| style(k).flex_grow).sum();
            let total_shrink: f32 = open().map(shrink_weight).sum();
            for k in open() {
                let base = base_main[line[k]];
                resolved_main[k] = if free > 0.0 && total_grow > 0.0 {
                    base + free * (style(k).flex_grow / total_grow)
                } else if free < 0.0 && total_shrink > 0.0 {
                    (base + free * (shrink_weight(k) / total_shrink)).max(0.0)
                } else {
                    base
                };
            }
            let too_small: Vec<usize> = open()
                .filter(|&k| resolved_main[k] < min_main[line[k]])
                .collect();
            if too_small.is_empty() {
                break;
            }
            for k in too_small {
                resolved_main[k] = min_main[line[k]];
                fixed[k] = true;
            }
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

/// Grid lines beyond this are clamped, so a stray `grid-row: 999999` stays cheap.
const MAX_GRID_LINE: usize = 1000;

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

    // Items may name lines past the template; those become implicit columns.
    let implicit_cols = items
        .iter()
        .filter_map(|&cid| {
            let placement = &tree.get(cid).style.grid_placement;
            Some(placement.col_start?.min(MAX_GRID_LINE) + 1)
        })
        .max()
        .unwrap_or(0);
    let columns = expand_auto_repeat(
        &pstyle.grid_template_columns,
        content_rect.width,
        pstyle.column_gap,
    );
    let num_cols = columns.len().max(area_cols).max(implicit_cols).max(1);
    // Place every item onto `(row, col, row_span, col_span)`
    let mut occupied: Vec<Vec<bool>> = Vec::new();
    let mut placements: Vec<(BoxId, usize, usize, usize, usize)> = Vec::with_capacity(items.len());

    for &cid in &items {
        let mut gp = tree.get(cid).style.grid_placement.clone();
        gp.row_start = gp.row_start.map(|line| line.min(MAX_GRID_LINE));
        gp.col_start = gp.col_start.map(|line| line.min(MAX_GRID_LINE));
        gp.row_span = gp.row_span.min(MAX_GRID_LINE);
        let (r, c, rs, cs) = if let Some(ref area_name) = gp.area
            && let Some(&(r0, c0, r_span, c_span)) = area_rects.get(area_name)
        {
            (r0, c0, r_span, c_span)
        } else if let (Some(r0), Some(c0)) = (gp.row_start, gp.col_start) {
            let span = gp.col_span.max(1).min(num_cols - c0);
            (r0, c0, gp.row_span.max(1), span)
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

    let columns = size_content_columns(
        tree,
        columns,
        num_cols,
        &placements,
        (content_rect, positioned_cb),
        pstyle.column_gap,
        shaper,
    );
    let col_widths = resolve_tracks(&columns, num_cols, content_rect.width, pstyle.column_gap);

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
        let rows: Vec<TrackSize> = pstyle
            .grid_template_rows
            .iter()
            .zip(&row_heights)
            .map(|(track, &content)| match track {
                TrackSize::MinContent | TrackSize::MaxContent => TrackSize::Px(content),
                other => other.clone(),
            })
            .collect();
        let resolved_rows = resolve_tracks(&rows, num_rows, ch, pstyle.row_gap);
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

/// Replaces `repeat(auto-fill, ...)` with the number of copies that fit into `width`.
fn expand_auto_repeat(tracks: &[TrackSize], width: f32, gap: f32) -> Vec<TrackSize> {
    let floor = |track: &TrackSize| match track {
        TrackSize::Px(px) => *px,
        TrackSize::Percent(pct) => width * pct / 100.0,
        TrackSize::MinMax(lo, hi) => match (lo.as_ref(), hi.as_ref()) {
            (TrackSize::Px(px), _) | (_, TrackSize::Px(px)) => *px,
            _ => 0.0,
        },
        _ => 0.0,
    };
    let mut out = Vec::with_capacity(tracks.len());
    for track in tracks {
        let TrackSize::AutoRepeat(pattern) = track else {
            out.push(track.clone());
            continue;
        };
        let copy: f32 = pattern.iter().map(|t| floor(t) + gap).sum();
        let mut left = width + gap - copy;
        out.extend(pattern.iter().cloned());
        while copy > gap && left >= copy && out.len() < MAX_GRID_LINE {
            out.extend(pattern.iter().cloned());
            left -= copy;
        }
    }
    out
}

/// Gives `auto`, `min-content` and `max-content` columns the width of their items. Space
/// that is left over goes to the `auto` columns when no `fr` column takes it.
fn size_content_columns(
    tree: &mut LayoutTree,
    mut columns: Vec<TrackSize>,
    count: usize,
    placements: &[(BoxId, usize, usize, usize, usize)],
    (content_rect, positioned_cb): (Rect, Rect),
    gap: f32,
    shaper: &dyn TextShaper,
) -> Vec<TrackSize> {
    // A grid without a column template is one column as wide as the grid.
    if count == 1 && matches!(columns.first(), None | Some(TrackSize::Auto)) {
        return columns;
    }
    if columns.is_empty() {
        return columns;
    }
    columns.resize(count, TrackSize::Auto);
    let flexible = columns.iter().any(|track| match track {
        TrackSize::Fr(_) => true,
        TrackSize::MinMax(_, hi) => !matches!(hi.as_ref(), TrackSize::Px(_)),
        _ => false,
    });
    let mut widths: Vec<Option<f32>> = columns
        .iter()
        .map(|track| {
            matches!(
                track,
                TrackSize::Auto | TrackSize::MinContent | TrackSize::MaxContent
            )
            .then_some(0.0)
        })
        .collect();
    for &(cid, _, col, _, span) in placements {
        let Some(Some(width)) = widths.get_mut(col).filter(|_| span == 1) else {
            continue;
        };
        let needed = if columns[col] == TrackSize::MinContent {
            min_content_width(tree, cid, content_rect, positioned_cb, shaper)
        } else {
            fit_content_width(tree, cid, content_rect, positioned_cb, shaper)
        };
        *width = width.max(needed + tree.get(cid).style.margin.horizontal());
    }

    let fixed: f32 = columns
        .iter()
        .map(|track| match track {
            TrackSize::Px(px) => *px,
            TrackSize::Percent(pct) => content_rect.width * pct / 100.0,
            _ => 0.0,
        })
        .sum();
    let content: f32 = widths.iter().flatten().sum();
    let room = (content_rect.width - gap * (count.saturating_sub(1) as f32) - fixed).max(0.0);
    let autos = columns.iter().filter(|t| **t == TrackSize::Auto).count();
    let extra = if flexible || autos == 0 {
        0.0
    } else {
        (room - content).max(0.0) / autos as f32
    };
    let scale = if content > room { room / content } else { 1.0 };
    for (track, width) in columns.iter_mut().zip(widths) {
        if let Some(width) = width {
            let grow = if *track == TrackSize::Auto {
                extra
            } else {
                0.0
            };
            *track = TrackSize::Px(width * scale + grow);
        }
    }
    columns
}

/// Border-box width of `id` when every line breaks as early as it can.
fn min_content_width(
    tree: &mut LayoutTree,
    id: BoxId,
    available: Rect,
    positioned_cb: Rect,
    shaper: &dyn TextShaper,
) -> f32 {
    let narrow = Rect::new(available.x, available.y, 0.0, available.height);
    layout_box(tree, id, narrow, positioned_cb, shaper);
    let style = &tree.get(id).style;
    if style.width.is_some() {
        return tree.get(id).border_box.width;
    }
    let edges = style.padding.horizontal() + style.border.horizontal();
    let (min, max) = (style.min_width, style.max_width);
    (clamp_dim(content_extent(tree, id), min, max) + edges).ceil()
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
            TrackSize::Auto
            | TrackSize::MinContent
            | TrackSize::MaxContent
            | TrackSize::AutoRepeat(_) => fr_weights[i] = 1.0,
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

/// Distributes the table width: narrow columns keep their content width and the
/// remaining space goes to the wide ones.
fn table_column_widths(
    tree: &mut LayoutTree,
    rows: &[(Option<BoxId>, Vec<BoxId>)],
    num_cols: usize,
    content: Rect,
    positioned_cb: Rect,
    shaper: &dyn TextShaper,
) -> Vec<f32> {
    let mut wanted = vec![0.0_f32; num_cols];
    for (_, cells) in rows {
        let mut col = 0;
        for &cell in cells {
            let span = tree.get(cell).colspan;
            if span == 1 {
                let width = fit_content_width(tree, cell, content, positioned_cb, shaper);
                wanted[col] = wanted[col].max(width);
            }
            col += span;
        }
    }
    let total: f32 = wanted.iter().sum();
    if total <= content.width {
        let extra = content.width - total;
        return wanted
            .iter()
            .map(|w| {
                if total > 0.0 {
                    w + extra * w / total
                } else {
                    content.width / num_cols as f32
                }
            })
            .collect();
    }
    let mut settled = vec![false; num_cols];
    loop {
        let open: f32 = (0..num_cols)
            .filter(|&i| !settled[i])
            .map(|i| wanted[i])
            .sum();
        let used: f32 = (0..num_cols)
            .filter(|&i| settled[i])
            .map(|i| wanted[i])
            .sum();
        let count = settled.iter().filter(|s| !**s).count().max(1);
        let fair = (content.width - used).max(0.0) / count as f32;
        let mut changed = false;
        for i in 0..num_cols {
            if !settled[i] && wanted[i] <= fair {
                settled[i] = true;
                changed = true;
            }
        }
        if !changed {
            let scale = (content.width - used).max(0.0) / open.max(1.0);
            for i in 0..num_cols {
                if !settled[i] {
                    wanted[i] *= scale;
                }
            }
            return wanted;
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
    let col_widths =
        table_column_widths(tree, &rows, num_cols, content_rect, positioned_cb, shaper);

    let mut cursor_y = content_rect.y;
    for (row_box_id, cells) in rows {
        let mut cursor_x = content_rect.x;
        let mut row_h = 0.0_f32;
        let mut col = 0_usize;

        for &cell_id in &cells {
            let span = tree.get(cell_id).colspan;
            let cell_w: f32 = col_widths.iter().skip(col).take(span).sum();
            col += span;
            let cell_cb = Rect::new(cursor_x, cursor_y, cell_w, content_rect.height);
            layout_with_width(tree, cell_id, cell_w, cell_cb, positioned_cb, shaper);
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

pub(crate) fn layout_out_of_flow_children(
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

        let width = match (style.width, style.inset_left, style.inset_right) {
            (Some(_), _, _) => None,
            (None, Some(l), Some(r)) => {
                Some((cb.width - l - r - style.margin.horizontal()).max(0.0))
            }
            _ => Some(fit_content_width(tree, cid, cb, cb, shaper)),
        };
        if let Some(width) = width {
            layout_with_width(tree, cid, width, cb, cb, shaper);
        } else {
            layout_box(tree, cid, cb, cb, shaper);
        }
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

pub(crate) fn apply_relative_or_sticky_offset(tree: &mut LayoutTree, id: BoxId, containing: Rect) {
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

pub(crate) fn shift_subtree(tree: &mut LayoutTree, id: BoxId, dx: f32, dy: f32) {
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
