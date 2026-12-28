//! Retained Display List generation from `LayoutTree` + `StyleTree` and
//! dirty-rectangle damage tracking between consecutive frames.

use crate::video::VideoSurfaceHandle;
use std::collections::HashMap;
use velo_dom::{Document, NodeId};
use velo_layout::{
    BoxId, BoxKind, FontSpec, LayoutBox, LayoutTree, OverflowMode, Rect,
    establishes_stacking_context,
};
use velo_style::{
    ComputedStyle, LengthContext, Position, Rgba, StyleTree, eval_length_px, parse_color,
    split_value_tokens,
};

/// A flat, backend-agnostic drawing command emitted in CSS painting order.
#[derive(Debug, Clone, PartialEq)]
pub enum PaintCommand {
    FillRect {
        rect: Rect,
        color: Rgba,
    },
    FillRoundedRect {
        rect: Rect,
        radius: f32,
        color: Rgba,
    },
    StrokeBorder {
        rect: Rect,
        widths: [f32; 4],
        radius: f32,
        color: Rgba,
    },
    BoxShadow {
        rect: Rect,
        offset_x: f32,
        offset_y: f32,
        blur: f32,
        radius: f32,
        color: Rgba,
    },
    LinearGradient {
        rect: Rect,
        angle_deg: f32,
        start_color: Rgba,
        end_color: Rgba,
    },
    DrawImage {
        rect: Rect,
        key: String,
    },
    DrawVideoFrame {
        rect: Rect,
        surface: VideoSurfaceHandle,
        frame_seq: u64,
    },
    DrawText {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        text: String,
        font: FontSpec,
        color: Rgba,
    },
    PushClip(Rect),
    PopClip,
    PushOpacity(f32),
    PopOpacity,
}

impl PaintCommand {
    /// Conservative bounding rectangle of this command (for damage tracking).
    #[must_use]
    pub fn bounds(&self) -> Option<Rect> {
        match self {
            Self::FillRect { rect, .. }
            | Self::FillRoundedRect { rect, .. }
            | Self::StrokeBorder { rect, .. }
            | Self::LinearGradient { rect, .. }
            | Self::DrawImage { rect, .. }
            | Self::DrawVideoFrame { rect, .. }
            | Self::PushClip(rect) => Some(*rect),
            Self::BoxShadow {
                rect,
                offset_x,
                offset_y,
                blur,
                ..
            } => Some(Rect::new(
                rect.x + *offset_x - *blur,
                rect.y + *offset_y - *blur,
                rect.width + *blur * 2.0,
                rect.height + *blur * 2.0,
            )),
            Self::DrawText {
                x,
                y,
                width,
                height,
                ..
            } => Some(Rect::new(*x, *y, *width, *height)),
            Self::PopClip | Self::PushOpacity(_) | Self::PopOpacity => None,
        }
    }
}

/// Ordered sequence of paint commands covering a viewport.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DisplayList {
    pub viewport: Rect,
    pub commands: Vec<PaintCommand>,
}

impl DisplayList {
    /// Converts CSS pixels to physical pixels. Text is re-rasterized at the scaled font
    /// size, so it stays sharp at every DPI.
    #[must_use]
    pub fn scaled(mut self, scale: f32) -> Self {
        if (scale - 1.0).abs() < f32::EPSILON {
            return self;
        }
        let rect = |r: &mut Rect| {
            *r = Rect::new(r.x * scale, r.y * scale, r.width * scale, r.height * scale);
        };
        rect(&mut self.viewport);
        for command in &mut self.commands {
            match command {
                PaintCommand::FillRect { rect: r, .. }
                | PaintCommand::LinearGradient { rect: r, .. }
                | PaintCommand::DrawImage { rect: r, .. }
                | PaintCommand::DrawVideoFrame { rect: r, .. }
                | PaintCommand::PushClip(r) => rect(r),
                PaintCommand::FillRoundedRect {
                    rect: r, radius, ..
                } => {
                    rect(r);
                    *radius *= scale;
                }
                PaintCommand::StrokeBorder {
                    rect: r,
                    widths,
                    radius,
                    ..
                } => {
                    rect(r);
                    for width in widths {
                        *width *= scale;
                    }
                    *radius *= scale;
                }
                PaintCommand::BoxShadow {
                    rect: r,
                    offset_x,
                    offset_y,
                    blur,
                    radius,
                    ..
                } => {
                    rect(r);
                    for value in [offset_x, offset_y, blur, radius] {
                        *value *= scale;
                    }
                }
                PaintCommand::DrawText {
                    x,
                    y,
                    width,
                    height,
                    font,
                    ..
                } => {
                    for value in [x, y, width, height, &mut font.size] {
                        *value *= scale;
                    }
                }
                PaintCommand::PopClip | PaintCommand::PushOpacity(_) | PaintCommand::PopOpacity => {
                }
            }
        }
        self
    }
}

/// Compares consecutive `DisplayList`s to report damaged screen regions needing repaint.
#[derive(Debug, Default)]
pub struct DamageTracker {
    previous: Option<DisplayList>,
}

impl DamageTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Computes dirty rectangles relative to the last submitted display list and stores `next`.
    pub fn diff_and_update(&mut self, next: &DisplayList) -> Vec<Rect> {
        let Some(prev) = &self.previous else {
            self.previous = Some(next.clone());
            return vec![next.viewport];
        };

        if prev.viewport != next.viewport {
            self.previous = Some(next.clone());
            return vec![next.viewport];
        }

        let mut dirty = Vec::new();
        let common = prev.commands.len().min(next.commands.len());
        for i in 0..common {
            if prev.commands[i] != next.commands[i] {
                if let Some(r) = prev.commands[i].bounds() {
                    dirty.push(r);
                }
                if let Some(r) = next.commands[i].bounds() {
                    dirty.push(r);
                }
            }
        }
        for cmd in &prev.commands[common..] {
            if let Some(r) = cmd.bounds() {
                dirty.push(r);
            }
        }
        for cmd in &next.commands[common..] {
            if let Some(r) = cmd.bounds() {
                dirty.push(r);
            }
        }

        self.previous = Some(next.clone());
        coalesce_rects(dirty, next.viewport)
    }
}

fn coalesce_rects(rects: Vec<Rect>, viewport: Rect) -> Vec<Rect> {
    let mut clipped: Vec<Rect> = rects
        .into_iter()
        .filter_map(|r| r.intersect(viewport))
        .collect();
    if clipped.len() <= 1 {
        return clipped;
    }
    // Merge overlapping dirty regions cleanly
    let mut merged: Vec<Rect> = Vec::with_capacity(clipped.len());
    for rect in clipped.drain(..) {
        if let Some(existing) = merged.iter_mut().find(|m| m.intersect(rect).is_some()) {
            let x1 = existing.x.min(rect.x);
            let y1 = existing.y.min(rect.y);
            let x2 = existing.right().max(rect.right());
            let y2 = existing.bottom().max(rect.bottom());
            *existing = Rect::new(x1, y1, x2 - x1, y2 - y1);
        } else {
            merged.push(rect);
        }
    }
    merged
}

/// Builds a CSS stacking-order `DisplayList` from `doc`, `styles`, and `layout`.
#[must_use]
pub fn build_display_list(doc: &Document, styles: &StyleTree, layout: &LayoutTree) -> DisplayList {
    let empty: HashMap<NodeId, (VideoSurfaceHandle, u64)> = HashMap::new();
    build_display_list_with_video(doc, styles, layout, &empty)
}

/// Builds a CSS stacking-order `DisplayList` including live `<video>` surface bindings
/// (`NodeId -> (VideoSurfaceHandle, frame_seq)`) for dirty-rect incremental video painting.
#[must_use]
pub fn build_display_list_with_video<S: std::hash::BuildHasher>(
    doc: &Document,
    styles: &StyleTree,
    layout: &LayoutTree,
    video_bindings: &HashMap<NodeId, (VideoSurfaceHandle, u64), S>,
) -> DisplayList {
    let mut list = DisplayList {
        viewport: layout.viewport,
        commands: Vec::new(),
    };
    let Some(root) = layout.root else {
        return list;
    };

    // Group boxes by stacking context order while preserving tree paint hierarchy
    paint_box_tree(
        doc,
        styles,
        layout,
        root,
        video_bindings,
        &mut list.commands,
    );
    list
}

fn paint_box_tree<S: std::hash::BuildHasher>(
    doc: &Document,
    styles: &StyleTree,
    layout: &LayoutTree,
    box_id: BoxId,
    video_bindings: &HashMap<NodeId, (VideoSurfaceHandle, u64), S>,
    out: &mut Vec<PaintCommand>,
) {
    let b = layout.get(box_id);
    let scroll_dx = if b.style.position == Position::Fixed {
        0.0
    } else {
        -layout.scroll_x
    };
    let scroll_dy = if b.style.position == Position::Fixed {
        0.0
    } else {
        -layout.scroll_y
    };
    let rect = Rect::new(
        b.border_box.x + scroll_dx,
        b.border_box.y + scroll_dy,
        b.border_box.width,
        b.border_box.height,
    );

    let pushed_opacity = b.style.opacity < 0.999;
    if pushed_opacity {
        out.push(PaintCommand::PushOpacity(b.style.opacity));
    }

    match &b.kind {
        BoxKind::Text(_) => {
            let color = b
                .parent
                .and_then(|p| layout.get(p).node)
                .and_then(|nid| styles.get(nid))
                .map_or(Rgba::BLACK, |s| s.inherited.color);
            for seg in &b.text_lines {
                if !seg.text.trim().is_empty() {
                    if b.style.underline {
                        let thickness = (b.style.font_size / 16.0).round().max(1.0);
                        out.push(PaintCommand::FillRect {
                            rect: Rect::new(
                                rect.x + seg.x,
                                rect.y
                                    + seg.y
                                    + f32::midpoint(seg.height, b.style.font_size * 0.95),
                                seg.width,
                                thickness,
                            ),
                            color,
                        });
                    }
                    out.push(PaintCommand::DrawText {
                        x: rect.x + seg.x,
                        y: rect.y + seg.y,
                        width: seg.width,
                        height: seg.height,
                        text: seg.text.clone(),
                        font: b.style.font(),
                        color,
                    });
                }
            }
        }
        BoxKind::Element | BoxKind::PseudoBefore | BoxKind::PseudoAfter => {
            let comp = b.node.and_then(|nid| styles.get(nid));
            emit_element_paint(doc, b, comp, rect, video_bindings, out);
            if b.kind == BoxKind::Element
                && let Some(marker) = b.node.and_then(|nid| list_marker(doc, styles, nid))
            {
                let font = b.style.font();
                let width = font.size * 0.55 * (marker.chars().count().min(6) as f32);
                let first_line = b.children.first().map_or(b.style.line_height, |&c| {
                    let c = layout.get(c);
                    c.text_lines
                        .first()
                        .map_or(c.style.line_height, |l| l.height)
                });
                out.push(PaintCommand::DrawText {
                    x: b.content_box.x + scroll_dx - width - font.size * 0.4,
                    y: b.content_box.y + scroll_dy,
                    width: width + font.size * 0.4,
                    height: first_line,
                    text: marker,
                    font,
                    color: comp.map_or(Rgba::BLACK, |c| c.inherited.color),
                });
            }

            let pushed_clip = b.style.overflow != OverflowMode::Visible;
            if pushed_clip {
                out.push(PaintCommand::PushClip(rect));
            }

            // Sort child boxes by stacking context `z-index` (negative -> 0/normal -> positive)
            let mut ordered_children: Vec<(i32, usize, BoxId)> = b
                .children
                .iter()
                .enumerate()
                .map(|(idx, &cid)| {
                    let cb = layout.get(cid);
                    let z = if establishes_stacking_context(cb) {
                        cb.style.z_index.unwrap_or(0)
                    } else {
                        0
                    };
                    (z, idx, cid)
                })
                .collect();
            ordered_children.sort_by_key(|&(z, idx, _)| (z, idx));

            for (_, _, cid) in ordered_children {
                paint_box_tree(doc, styles, layout, cid, video_bindings, out);
            }

            if pushed_clip {
                out.push(PaintCommand::PopClip);
            }
        }
    }

    if pushed_opacity {
        out.push(PaintCommand::PopOpacity);
    }
}

fn emit_element_paint<S: std::hash::BuildHasher>(
    doc: &Document,
    b: &LayoutBox,
    comp: Option<&ComputedStyle>,
    rect: Rect,
    video_bindings: &HashMap<NodeId, (VideoSurfaceHandle, u64), S>,
    out: &mut Vec<PaintCommand>,
) {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }

    let len_ctx = LengthContext {
        font_size_px: b.style.font_size,
        ..LengthContext::default()
    };
    let radius = comp
        .and_then(|c| c.get_property("border-radius"))
        .and_then(|v| eval_length_px(v, len_ctx))
        .unwrap_or(0.0)
        .max(0.0);

    // 1. Box shadow (painted beneath background)
    if let Some(c) = comp
        && let Some(shadow_raw) = c.get_property("box-shadow")
        && let Some((ox, oy, blur, col)) = parse_box_shadow(shadow_raw, len_ctx, c.inherited.color)
    {
        out.push(PaintCommand::BoxShadow {
            rect,
            offset_x: ox,
            offset_y: oy,
            blur,
            radius,
            color: col,
        });
    }

    // 2. Background color
    if let Some(c) = comp
        && c.box_props.background_color.a > 0
    {
        if radius > 0.0 {
            out.push(PaintCommand::FillRoundedRect {
                rect,
                radius,
                color: c.box_props.background_color,
            });
        } else {
            out.push(PaintCommand::FillRect {
                rect,
                color: c.box_props.background_color,
            });
        }
    }

    // 3. Linear gradient (`background-image` or `background`)
    if let Some(c) = comp {
        let bg_src = c
            .get_property("background-image")
            .or_else(|| c.get_property("background"));
        if let Some(raw) = bg_src
            && let Some((angle, start_c, end_c)) = parse_linear_gradient(raw, c.inherited.color)
        {
            out.push(PaintCommand::LinearGradient {
                rect,
                angle_deg: angle,
                start_color: start_c,
                end_color: end_c,
            });
        }
    }

    // 4. Replaced `<img>`, `<video>`, and `<canvas>` elements
    if let Some(nid) = b.node {
        if doc.tag_name(nid) == Some("img")
            && let Some(src) = doc.get_attribute(nid, "src")
            && !src.is_empty()
        {
            out.push(PaintCommand::DrawImage {
                rect,
                key: src.to_owned(),
            });
        } else if matches!(doc.tag_name(nid), Some("video" | "canvas"))
            && let Some(&(surface, frame_seq)) = video_bindings.get(&nid)
        {
            out.push(PaintCommand::DrawVideoFrame {
                rect,
                surface,
                frame_seq,
            });
        }
    }

    // 5. Border stroke
    let bw = b.style.border;
    if bw.top > 0.0 || bw.right > 0.0 || bw.bottom > 0.0 || bw.left > 0.0 {
        let current = comp.map_or(Rgba::BLACK, |c| c.inherited.color);
        let side_color = |name: &str| {
            comp.and_then(|c| c.get_property(name))
                .and_then(|v| parse_color(v, Some(current)))
                .unwrap_or(current)
        };
        let widths = [bw.top, bw.right, bw.bottom, bw.left];
        let colors = [
            side_color("border-top-color"),
            side_color("border-right-color"),
            side_color("border-bottom-color"),
            side_color("border-left-color"),
        ];
        if colors.iter().all(|c| *c == colors[0]) {
            if colors[0].a > 0 {
                out.push(PaintCommand::StrokeBorder {
                    rect,
                    widths,
                    radius,
                    color: colors[0],
                });
            }
        } else {
            for (side, color) in colors.into_iter().enumerate() {
                let mut only = [0.0; 4];
                only[side] = widths[side];
                if color.a > 0 && widths[side] > 0.0 {
                    out.push(PaintCommand::StrokeBorder {
                        rect,
                        widths: only,
                        radius,
                        color,
                    });
                }
            }
        }
    }
}

/// Marker of a list item (`None` for other elements and `list-style: none`).
fn list_marker(doc: &Document, styles: &StyleTree, node: NodeId) -> Option<String> {
    if doc.tag_name(node) != Some("li") {
        return None;
    }
    let list = doc.node(node).parent?;
    let kind = [node, list].iter().find_map(|&id| {
        let style = styles.get(id)?;
        style
            .get_property("list-style-type")
            .or_else(|| style.get_property("list-style"))
    });
    if kind.is_some_and(|k| k.contains("none")) {
        return None;
    }
    if doc.tag_name(list) != Some("ol") {
        return Some(String::from("\u{2022}"));
    }
    let mut index = 1;
    let mut cur = doc.node(node).prev_sibling;
    while let Some(id) = cur {
        index += usize::from(doc.tag_name(id) == Some("li"));
        cur = doc.node(id).prev_sibling;
    }
    Some(format!("{index}."))
}

fn parse_box_shadow(raw: &str, ctx: LengthContext, current: Rgba) -> Option<(f32, f32, f32, Rgba)> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("none") {
        return None;
    }
    let mut lengths = Vec::new();
    let mut color = Rgba::new(0, 0, 0, 128);
    // Split carefully keeping `rgba(...)` intact
    let tokens = split_value_tokens(trimmed);
    for tok in tokens {
        if let Some(c) = parse_color(tok, Some(current)) {
            color = c;
        } else if let Some(px) = eval_length_px(tok, ctx) {
            lengths.push(px);
        }
    }
    if lengths.len() < 2 {
        return None;
    }
    let ox = lengths[0];
    let oy = lengths[1];
    let blur = lengths.get(2).copied().unwrap_or(0.0).max(0.0);
    Some((ox, oy, blur, color))
}

fn parse_linear_gradient(raw: &str, current: Rgba) -> Option<(f32, Rgba, Rgba)> {
    let lower = raw.trim();
    let start_idx = lower.to_ascii_lowercase().find("linear-gradient(")?;
    let inner_start = start_idx + "linear-gradient(".len();
    let rest = &lower[inner_start..];
    let mut depth = 1_u32;
    let mut end_rel = None;
    for (i, ch) in rest.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    end_rel = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let inside = &rest[..end_rel?];
    let parts = split_top_level_commas(inside);
    if parts.len() < 2 {
        return None;
    }

    let mut angle = 180.0_f32;
    let mut color_start_idx = 0_usize;
    let first = parts[0].trim().to_ascii_lowercase();
    if let Some(deg) = first
        .strip_suffix("deg")
        .and_then(|s| s.parse::<f32>().ok())
    {
        angle = deg;
        color_start_idx = 1;
    } else if first == "to right" {
        angle = 90.0;
        color_start_idx = 1;
    } else if first == "to left" {
        angle = 270.0;
        color_start_idx = 1;
    } else if first == "to bottom" {
        angle = 180.0;
        color_start_idx = 1;
    } else if first == "to top" {
        angle = 0.0;
        color_start_idx = 1;
    }

    if parts.len() < color_start_idx + 2 {
        return None;
    }
    let c1 = parse_color(parts[color_start_idx].trim(), Some(current))?;
    let c2 = parse_color(parts[parts.len() - 1].trim(), Some(current))?;
    Some((angle, c1, c2))
}

fn split_top_level_commas(raw: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0_usize;
    let mut paren = 0_u32;
    for (idx, ch) in raw.char_indices() {
        match ch {
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            ',' if paren == 0 => {
                out.push(&raw[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    out.push(&raw[start..]);
    out
}
