//! Inline formatting: text, inline elements and atomic inline boxes share line boxes,
//! with whitespace collapsing across element boundaries and `text-align`.

use crate::box_tree::{BoxId, BoxKind, DisplayMode, FloatSide, LayoutTree, Rect, TextAlign};
use crate::flow::{
    apply_relative_or_sticky_offset, fit_content_width, is_inline_level, is_out_of_flow,
    layout_box, layout_out_of_flow_children, layout_with_width, shift_subtree,
};
use crate::text::{FontSpec, LineSegment, TextShaper, WhiteSpace};

/// Tolerance for sums of separately measured words.
const EPSILON: f32 = 0.5;

enum Piece {
    Text { owner: BoxId, line: usize },
    Atomic { id: BoxId, height: f32 },
}

struct InlineRun<'a> {
    shaper: &'a dyn TextShaper,
    content: Rect,
    positioned_cb: Rect,
    align: TextAlign,
    left: f32,
    right: f32,
    x: f32,
    y: f32,
    height: f32,
    pieces: Vec<Piece>,
    /// A collapsible space seen since the last piece of content on this line.
    space: bool,
    texts: Vec<BoxId>,
    wrappers: Vec<BoxId>,
}

/// Lays out consecutive inline-level siblings from `line.y` and returns the bottom edge.
pub(crate) fn layout_inline_run(
    tree: &mut LayoutTree,
    children: &[BoxId],
    line: Rect,
    align: TextAlign,
    positioned_cb: Rect,
    shaper: &dyn TextShaper,
) -> f32 {
    let mut run = InlineRun {
        shaper,
        content: line,
        positioned_cb,
        align,
        left: line.x,
        right: line.right(),
        x: line.x,
        y: line.y,
        height: 0.0,
        pieces: Vec::new(),
        space: false,
        texts: Vec::new(),
        wrappers: Vec::new(),
    };
    run.start_line(tree);
    for &id in children {
        run.place(tree, id);
    }
    if !run.pieces.is_empty() {
        run.finish_line(tree, 0.0);
    }
    run.resolve_boxes(tree);
    run.y
}

impl InlineRun<'_> {
    fn start_line(&mut self, tree: &LayoutTree) {
        let (left, width) = tree.floats.available_span(self.y, self.content);
        self.left = left;
        self.right = left + width;
        self.x = left;
        self.height = 0.0;
        self.space = false;
        self.pieces.clear();
    }

    fn finish_line(&mut self, tree: &mut LayoutTree, min_height: f32) {
        let height = self.height.max(min_height);
        let free = (self.right - self.x).max(0.0);
        let dx = match self.align {
            TextAlign::Start => 0.0,
            TextAlign::Center => free * 0.5,
            TextAlign::End => free,
        };
        for piece in std::mem::take(&mut self.pieces) {
            match piece {
                Piece::Text { owner, line } => {
                    let segment = &mut tree.get_mut(owner).text_lines[line];
                    segment.x += dx;
                    segment.y += height - segment.height;
                }
                Piece::Atomic { id, height: own } => {
                    shift_subtree(tree, id, dx, height - own);
                }
            }
        }
        self.y += height;
        self.start_line(tree);
    }

    /// Moves an empty line below floats that leave too little room for `width`.
    fn clear_narrow_floats(&mut self, tree: &LayoutTree, width: f32) {
        while self.pieces.is_empty()
            && self.x + width > self.right + EPSILON
            && let Some(next) = tree.floats.next_band(self.y)
        {
            self.y = next;
            self.start_line(tree);
        }
    }

    fn place(&mut self, tree: &mut LayoutTree, id: BoxId) {
        let b = tree.get(id);
        if is_out_of_flow(&b.style) {
            return;
        }
        if let BoxKind::Text(text) = &b.kind {
            let text = text.clone();
            self.place_text(tree, id, &text);
            return;
        }
        let style = b.style.clone();
        if !is_inline_level(&style, &b.kind) && style.float == FloatSide::None {
            self.place_block(tree, id);
        } else if style.display == DisplayMode::Inline
            && style.width.is_none()
            && style.height.is_none()
            && style.aspect_ratio.is_none()
            && style.float == FloatSide::None
        {
            let edge_left = style.margin.left + style.border.left + style.padding.left;
            let edge_right = style.margin.right + style.border.right + style.padding.right;
            if edge_left > 0.0 && self.space {
                self.x += self.space_width(style.font());
                self.space = false;
            }
            self.x += edge_left;
            for child in tree.get(id).children.clone() {
                self.place(tree, child);
            }
            self.x += edge_right;
            self.wrappers.push(id);
        } else {
            self.place_atomic(tree, id);
        }
    }

    /// A block inside inline content interrupts the line and takes the full width.
    fn place_block(&mut self, tree: &mut LayoutTree, id: BoxId) {
        if !self.pieces.is_empty() {
            self.finish_line(tree, 0.0);
        }
        let area = Rect::new(self.content.x, self.y, self.content.width, 0.0);
        layout_box(tree, id, area, self.positioned_cb, self.shaper);
        let b = tree.get(id);
        self.y = b.border_box.bottom() + b.style.margin.bottom;
        self.start_line(tree);
    }

    fn place_atomic(&mut self, tree: &mut LayoutTree, id: BoxId) {
        let style = tree.get(id).style.clone();
        let area = Rect::new(self.content.x, self.y, self.content.width, 0.0);
        let width = fit_content_width(tree, id, area, self.positioned_cb, self.shaper);
        let outer = width + style.margin.horizontal();
        if self.space {
            self.x += self.space_width(style.font());
            self.space = false;
        }
        let wraps = !matches!(style.white_space, WhiteSpace::NoWrap | WhiteSpace::Pre);
        if wraps && !self.pieces.is_empty() && self.x + outer > self.right + EPSILON {
            self.finish_line(tree, 0.0);
        }
        self.clear_narrow_floats(tree, outer);
        let area = Rect::new(self.x, self.y, outer, 0.0);
        layout_with_width(tree, id, width, area, self.positioned_cb, self.shaper);
        let height = tree.get(id).border_box.height + style.margin.vertical();
        self.pieces.push(Piece::Atomic { id, height });
        self.x += outer;
        self.height = self.height.max(height);
    }

    fn space_width(&self, font: FontSpec) -> f32 {
        self.shaper.measure_font(" ", font).width
    }

    fn place_text(&mut self, tree: &mut LayoutTree, id: BoxId, text: &str) {
        let style = tree.get(id).style.clone();
        let font = style.font();
        let line_height = style.line_height.max(font.size);
        tree.get_mut(id).text_lines.clear();
        self.texts.push(id);

        if matches!(style.white_space, WhiteSpace::Pre | WhiteSpace::PreWrap) {
            let wraps = style.white_space == WhiteSpace::PreWrap;
            for (index, line) in text.split('\n').enumerate() {
                if index > 0 {
                    self.finish_line(tree, line_height);
                }
                let line = line.trim_end_matches('\r').replace('\t', "        ");
                let mut segment = String::new();
                let mut start = self.x;
                for word in line.split_inclusive(' ') {
                    let width = self.shaper.measure_font(word, font).width;
                    if wraps && self.x > self.left && self.x + width > self.right + EPSILON {
                        self.push_segment(tree, id, &segment, start, font, line_height);
                        segment.clear();
                        self.finish_line(tree, line_height);
                        start = self.x;
                    }
                    segment.push_str(word);
                    self.x += width;
                }
                self.push_segment(tree, id, &segment, start, font, line_height);
            }
            return;
        }

        let wraps = style.white_space == WhiteSpace::Normal;
        let gap = self.space_width(font);
        if text.starts_with(|c: char| c.is_ascii_whitespace()) && !self.pieces.is_empty() {
            self.space = true;
        }
        let mut segment = String::new();
        let mut start = self.x;
        for word in text.split_ascii_whitespace() {
            let width = self.shaper.measure_font(word, font).width;
            let mut space = if self.space { gap } else { 0.0 };
            let has_content = !self.pieces.is_empty() || !segment.is_empty();
            if wraps && has_content && self.x + space + width > self.right + EPSILON {
                self.push_segment(tree, id, &segment, start, font, line_height);
                segment.clear();
                self.finish_line(tree, 0.0);
                space = 0.0;
            }
            if wraps && segment.is_empty() {
                self.clear_narrow_floats(tree, width);
            }
            if segment.is_empty() {
                start = self.x + space;
            } else if space > 0.0 {
                segment.push(' ');
            }
            segment.push_str(word);
            self.x += space + width;
            self.space = true;
        }
        self.push_segment(tree, id, &segment, start, font, line_height);
        let ends_with_space = text.ends_with(|c: char| c.is_ascii_whitespace());
        self.space = ends_with_space && !self.pieces.is_empty();
    }

    fn push_segment(
        &mut self,
        tree: &mut LayoutTree,
        owner: BoxId,
        text: &str,
        x: f32,
        font: FontSpec,
        line_height: f32,
    ) {
        if text.is_empty() {
            return;
        }
        let metrics = self.shaper.measure_font(text, font);
        let height = line_height.max(metrics.height);
        let lines = &mut tree.get_mut(owner).text_lines;
        lines.push(LineSegment {
            text: text.to_owned(),
            x,
            y: self.y,
            width: metrics.width,
            height,
            ellipsized: false,
        });
        self.pieces.push(Piece::Text {
            owner,
            line: lines.len() - 1,
        });
        self.x = x + metrics.width;
        self.height = self.height.max(height);
    }

    /// Derives box rectangles from the placed fragments once every line is final.
    fn resolve_boxes(&self, tree: &mut LayoutTree) {
        for &id in &self.texts {
            let b = tree.get_mut(id);
            let rect = b
                .text_lines
                .iter()
                .map(|l| Rect::new(l.x, l.y, l.width, l.height))
                .reduce(union)
                .unwrap_or_else(|| Rect::new(self.x, self.y, 0.0, 0.0));
            for line in &mut b.text_lines {
                line.x -= rect.x;
                line.y -= rect.y;
            }
            b.border_box = rect;
            b.content_box = rect;
        }
        // Children were recorded before their parents, so nested unions are ready.
        for &id in &self.wrappers {
            let b = tree.get(id);
            let style = b.style.clone();
            let content = b
                .children
                .iter()
                .map(|&c| tree.get(c))
                .filter(|c| !is_out_of_flow(&c.style))
                .map(|c| c.border_box)
                .filter(|r| r.width > 0.0 || r.height > 0.0)
                .reduce(union)
                .unwrap_or_else(|| Rect::new(self.x, self.y, 0.0, 0.0));
            let b = tree.get_mut(id);
            b.content_box = content;
            b.border_box = Rect::new(
                content.x - style.padding.left - style.border.left,
                content.y - style.padding.top - style.border.top,
                content.width + style.padding.horizontal() + style.border.horizontal(),
                content.height + style.padding.vertical() + style.border.vertical(),
            );
        }
        for &id in &self.wrappers {
            layout_out_of_flow_children(tree, id, self.positioned_cb, self.shaper);
            apply_relative_or_sticky_offset(tree, id, self.content);
        }
    }
}

fn union(a: Rect, b: Rect) -> Rect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    Rect::new(
        x,
        y,
        a.right().max(b.right()) - x,
        a.bottom().max(b.bottom()) - y,
    )
}
