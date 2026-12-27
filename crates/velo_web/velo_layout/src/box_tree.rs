//! Flat arena Layout Box Tree (`LayoutTree`, `LayoutBox`, `BoxId(u32)`) generated
//! from `velo_dom::Document` + `velo_style::StyleTree`.

use crate::text::{LineSegment, TextOverflow, WhiteSpace};
use std::collections::HashMap;
use velo_dom::{Document, NodeData, NodeId};
use velo_style::{ComputedStyle, Display, LengthContext, Position, StyleTree, eval_length_px};

/// Strongly-typed 32-bit arena index into `LayoutTree::boxes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BoxId(pub u32);

/// Axis-aligned rectangle in CSS pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    #[must_use]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[must_use]
    pub fn right(self) -> f32 {
        self.x + self.width
    }

    #[must_use]
    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    #[must_use]
    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    #[must_use]
    pub fn intersect(self, other: Self) -> Option<Self> {
        let x1 = self.x.max(other.x);
        let y1 = self.y.max(other.y);
        let x2 = self.right().min(other.right());
        let y2 = self.bottom().min(other.bottom());
        if x2 <= x1 || y2 <= y1 {
            None
        } else {
            Some(Self::new(x1, y1, x2 - x1, y2 - y1))
        }
    }
}

/// Four-sided box edges (`margin`, `padding`, `border`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EdgeSizes {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl EdgeSizes {
    #[must_use]
    pub fn horizontal(self) -> f32 {
        self.left + self.right
    }

    #[must_use]
    pub fn vertical(self) -> f32 {
        self.top + self.bottom
    }
}

/// Complete layout display classification including flex, grid, and table modes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DisplayMode {
    None,
    Contents,
    Block,
    #[default]
    Inline,
    InlineBlock,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    Table,
    TableRow,
    TableCell,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BoxSizing {
    #[default]
    ContentBox,
    BorderBox,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FloatSide {
    #[default]
    None,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ClearSide {
    #[default]
    None,
    Left,
    Right,
    Both,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OverflowMode {
    #[default]
    Visible,
    Hidden,
    Scroll,
    Auto,
    Clip,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FlexDirection {
    #[default]
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FlexWrap {
    #[default]
    NoWrap,
    Wrap,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum JustifyContent {
    #[default]
    FlexStart,
    FlexEnd,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AlignItems {
    #[default]
    Stretch,
    FlexStart,
    FlexEnd,
    Center,
}

/// Parsed CSS Grid track sizing definition.
#[derive(Debug, Clone, PartialEq)]
pub enum TrackSize {
    Px(f32),
    Percent(f32),
    Fr(f32),
    Auto,
    MinMax(Box<TrackSize>, Box<TrackSize>),
}

/// Explicit grid placement (`grid-column` / `grid-row` or `grid-area`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GridPlacement {
    pub area: Option<String>,
    pub col_start: Option<usize>,
    pub col_span: usize,
    pub row_start: Option<usize>,
    pub row_span: usize,
}

/// Resolved layout parameters extracted once per box from `ComputedStyle`.
#[derive(Debug, Clone)]
pub struct LayoutStyle {
    pub display: DisplayMode,
    pub position: Position,
    pub box_sizing: BoxSizing,
    pub float: FloatSide,
    pub clear: ClearSide,
    pub overflow: OverflowMode,
    pub pointer_events_none: bool,
    pub z_index: Option<i32>,
    pub opacity: f32,
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub min_width: Option<f32>,
    pub max_width: Option<f32>,
    pub min_height: Option<f32>,
    pub max_height: Option<f32>,
    pub aspect_ratio: Option<f32>,
    pub margin: EdgeSizes,
    pub padding: EdgeSizes,
    pub border: EdgeSizes,
    pub inset_top: Option<f32>,
    pub inset_right: Option<f32>,
    pub inset_bottom: Option<f32>,
    pub inset_left: Option<f32>,
    pub font_size: f32,
    pub font_weight: u16,
    pub line_height: f32,
    pub white_space: WhiteSpace,
    pub text_overflow: TextOverflow,
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub justify_content: JustifyContent,
    pub align_items: AlignItems,
    pub align_self: Option<AlignItems>,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: Option<f32>,
    pub order: i32,
    pub row_gap: f32,
    pub column_gap: f32,
    pub grid_template_columns: Vec<TrackSize>,
    pub grid_template_rows: Vec<TrackSize>,
    pub grid_template_areas: Vec<Vec<String>>,
    pub grid_placement: GridPlacement,
}

impl Default for LayoutStyle {
    fn default() -> Self {
        Self {
            display: DisplayMode::Inline,
            position: Position::Static,
            box_sizing: BoxSizing::ContentBox,
            float: FloatSide::None,
            clear: ClearSide::None,
            overflow: OverflowMode::Visible,
            pointer_events_none: false,
            z_index: None,
            opacity: 1.0,
            width: None,
            height: None,
            min_width: None,
            max_width: None,
            min_height: None,
            max_height: None,
            aspect_ratio: None,
            margin: EdgeSizes::default(),
            padding: EdgeSizes::default(),
            border: EdgeSizes::default(),
            inset_top: None,
            inset_right: None,
            inset_bottom: None,
            inset_left: None,
            font_size: 16.0,
            font_weight: 400,
            line_height: 19.2,
            white_space: WhiteSpace::Normal,
            text_overflow: TextOverflow::Clip,
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::NoWrap,
            justify_content: JustifyContent::FlexStart,
            align_items: AlignItems::Stretch,
            align_self: None,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: None,
            order: 0,
            row_gap: 0.0,
            column_gap: 0.0,
            grid_template_columns: Vec::new(),
            grid_template_rows: Vec::new(),
            grid_template_areas: Vec::new(),
            grid_placement: GridPlacement {
                area: None,
                col_start: None,
                col_span: 1,
                row_start: None,
                row_span: 1,
            },
        }
    }
}

/// Discriminated role of a box in the layout arena.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoxKind {
    Element,
    Text(String),
    PseudoBefore,
    PseudoAfter,
}

/// Single node inside `LayoutTree::boxes`.
#[derive(Debug, Clone)]
pub struct LayoutBox {
    pub id: BoxId,
    pub node: Option<NodeId>,
    pub parent: Option<BoxId>,
    pub children: Vec<BoxId>,
    pub kind: BoxKind,
    pub style: LayoutStyle,
    /// Border-box rectangle in document coordinates (or viewport coordinates for `position: fixed`).
    pub border_box: Rect,
    /// Content-box rectangle inside padding + border.
    pub content_box: Rect,
    /// Laid-out text segments for `BoxKind::Text`.
    pub text_lines: Vec<LineSegment>,
    /// HTML table `colspan` (1 by default).
    pub colspan: usize,
}

/// Contiguous arena holding all laid-out boxes and DOM-to-box mapping.
#[derive(Debug, Clone)]
pub struct LayoutTree {
    pub boxes: Vec<LayoutBox>,
    pub root: Option<BoxId>,
    pub viewport: Rect,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub node_to_box: HashMap<NodeId, BoxId>,
}

impl LayoutTree {
    #[must_use]
    pub fn new(viewport: Rect, scroll_x: f32, scroll_y: f32) -> Self {
        Self {
            boxes: Vec::new(),
            root: None,
            viewport,
            scroll_x,
            scroll_y,
            node_to_box: HashMap::new(),
        }
    }

    pub fn alloc_box(
        &mut self,
        node: Option<NodeId>,
        parent: Option<BoxId>,
        kind: BoxKind,
        style: LayoutStyle,
        colspan: usize,
    ) -> BoxId {
        let id = BoxId(self.boxes.len() as u32);
        self.boxes.push(LayoutBox {
            id,
            node,
            parent,
            children: Vec::new(),
            kind,
            style,
            border_box: Rect::default(),
            content_box: Rect::default(),
            text_lines: Vec::new(),
            colspan: colspan.max(1),
        });
        if let Some(p) = parent {
            self.boxes[p.0 as usize].children.push(id);
        }
        if let Some(n) = node {
            self.node_to_box.entry(n).or_insert(id);
        }
        id
    }

    #[must_use]
    pub fn get(&self, id: BoxId) -> &LayoutBox {
        &self.boxes[id.0 as usize]
    }

    pub fn get_mut(&mut self, id: BoxId) -> &mut LayoutBox {
        &mut self.boxes[id.0 as usize]
    }

    #[must_use]
    pub fn box_for_node(&self, node: NodeId) -> Option<&LayoutBox> {
        let id = *self.node_to_box.get(&node)?;
        Some(self.get(id))
    }
}

/// Constructs the flat `LayoutTree` from `Document` + `StyleTree`, honoring `display: none`,
/// `display: contents`, and `::before`/`::after` generated content.
#[must_use]
pub fn build_box_tree(
    doc: &Document,
    styles: &StyleTree,
    viewport: Rect,
    scroll_x: f32,
    scroll_y: f32,
) -> LayoutTree {
    let mut tree = LayoutTree::new(viewport, scroll_x, scroll_y);
    let root_dom = doc.find_first_tag(doc.root, "html").unwrap_or(doc.root);
    build_subtree(doc, styles, root_dom, None, viewport, &mut tree);
    if !tree.boxes.is_empty() {
        tree.root = Some(BoxId(0));
    }
    tree
}

fn build_subtree(
    doc: &Document,
    styles: &StyleTree,
    node: NodeId,
    parent_box: Option<BoxId>,
    viewport: Rect,
    tree: &mut LayoutTree,
) {
    match &doc.node(node).data {
        NodeData::Document | NodeData::DocumentFragment | NodeData::ShadowRoot(_) => {
            for child in doc.flat_tree_children(node) {
                build_subtree(doc, styles, child, parent_box, viewport, tree);
            }
        }
        NodeData::Element(_) => {
            let computed = styles.get(node);
            let tag = doc.tag_name(node);
            let layout_style = computed.map_or_else(
                || default_layout_style_for_tag(tag),
                |c| extract_layout_style(c, tag, viewport),
            );

            match layout_style.display {
                DisplayMode::None => {}
                DisplayMode::Contents => {
                    // Promote flat-tree children directly into `parent_box` without creating a box for `node`
                    for child in doc.flat_tree_children(node) {
                        build_subtree(doc, styles, child, parent_box, viewport, tree);
                    }
                }
                _ => {
                    let colspan = doc
                        .get_attribute(node, "colspan")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(1);
                    let box_id = tree.alloc_box(
                        Some(node),
                        parent_box,
                        BoxKind::Element,
                        layout_style,
                        colspan,
                    );

                    // Generated `::before` pseudo-element
                    if let Some(comp) = computed
                        && let Some(before) = &comp.before
                        && let Some(content) = extract_pseudo_content(before)
                    {
                        let pstyle = extract_layout_style(before, None, viewport);
                        let pid = tree.alloc_box(
                            Some(node),
                            Some(box_id),
                            BoxKind::PseudoBefore,
                            pstyle.clone(),
                            1,
                        );
                        let _ = tree.alloc_box(
                            Some(node),
                            Some(pid),
                            BoxKind::Text(content),
                            pstyle,
                            1,
                        );
                    }

                    for child in doc.flat_tree_children(node) {
                        build_subtree(doc, styles, child, Some(box_id), viewport, tree);
                    }

                    // Generated `::after` pseudo-element
                    if let Some(comp) = computed
                        && let Some(after) = &comp.after
                        && let Some(content) = extract_pseudo_content(after)
                    {
                        let pstyle = extract_layout_style(after, None, viewport);
                        let pid = tree.alloc_box(
                            Some(node),
                            Some(box_id),
                            BoxKind::PseudoAfter,
                            pstyle.clone(),
                            1,
                        );
                        let _ = tree.alloc_box(
                            Some(node),
                            Some(pid),
                            BoxKind::Text(content),
                            pstyle,
                            1,
                        );
                    }
                }
            }
        }
        NodeData::Text(text) => {
            let Some(pbox) = parent_box else {
                return;
            };
            let parent_ws = tree.get(pbox).style.white_space;
            let keep = matches!(parent_ws, WhiteSpace::Pre | WhiteSpace::PreWrap)
                || !text.trim().is_empty();
            if keep {
                let inherited_style = LayoutStyle {
                    display: DisplayMode::Inline,
                    font_size: tree.get(pbox).style.font_size,
                    font_weight: tree.get(pbox).style.font_weight,
                    line_height: tree.get(pbox).style.line_height,
                    white_space: parent_ws,
                    text_overflow: tree.get(pbox).style.text_overflow,
                    ..LayoutStyle::default()
                };
                let _ = tree.alloc_box(
                    Some(node),
                    Some(pbox),
                    BoxKind::Text(text.clone()),
                    inherited_style,
                    1,
                );
            }
        }
        NodeData::Comment(_) | NodeData::DocumentType { .. } => {}
    }
}

fn extract_pseudo_content(style: &ComputedStyle) -> Option<String> {
    let raw = style.get_property("content")?.trim();
    if raw.eq_ignore_ascii_case("none") || raw.eq_ignore_ascii_case("normal") {
        return None;
    }
    let unquoted = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(raw);
    Some(unquoted.to_owned())
}

fn default_layout_style_for_tag(tag: Option<&str>) -> LayoutStyle {
    let display = match tag {
        Some("table") => DisplayMode::Table,
        Some("tr") => DisplayMode::TableRow,
        Some("td" | "th") => DisplayMode::TableCell,
        Some("tbody" | "thead" | "tfoot" | "slot") => DisplayMode::Contents,
        Some("head" | "title" | "meta" | "link" | "style" | "script" | "template") => {
            DisplayMode::None
        }
        Some(
            "html" | "body" | "div" | "p" | "section" | "article" | "main" | "header" | "footer"
            | "nav" | "aside" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ul" | "ol" | "li"
            | "form" | "pre" | "blockquote",
        ) => DisplayMode::Block,
        _ => DisplayMode::Inline,
    };
    LayoutStyle {
        display,
        ..LayoutStyle::default()
    }
}

fn extract_layout_style(comp: &ComputedStyle, tag: Option<&str>, viewport: Rect) -> LayoutStyle {
    let len_ctx = LengthContext {
        font_size_px: comp.inherited.font_size,
        root_font_size_px: 16.0,
        viewport_width: viewport.width,
        viewport_height: viewport.height,
        percent_base: viewport.width,
    };

    let display = match comp
        .get_property("display")
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("none") => DisplayMode::None,
        Some("contents") => DisplayMode::Contents,
        Some("block") => DisplayMode::Block,
        Some("inline") => DisplayMode::Inline,
        Some("inline-block") => DisplayMode::InlineBlock,
        Some("flex") => DisplayMode::Flex,
        Some("inline-flex") => DisplayMode::InlineFlex,
        Some("grid") => DisplayMode::Grid,
        Some("inline-grid") => DisplayMode::InlineGrid,
        Some("table") => DisplayMode::Table,
        Some("table-row") => DisplayMode::TableRow,
        Some("table-cell") => DisplayMode::TableCell,
        _ => match tag {
            Some("table") => DisplayMode::Table,
            Some("tr") => DisplayMode::TableRow,
            Some("td" | "th") => DisplayMode::TableCell,
            Some("tbody" | "thead" | "tfoot" | "slot") => DisplayMode::Contents,
            _ => match comp.box_props.display {
                Display::None => DisplayMode::None,
                Display::Contents => DisplayMode::Contents,
                Display::Block => DisplayMode::Block,
                Display::Inline => DisplayMode::Inline,
                Display::InlineBlock => DisplayMode::InlineBlock,
                Display::Flex => DisplayMode::Flex,
                Display::Grid => DisplayMode::Grid,
            },
        },
    };

    let mut margin = EdgeSizes {
        top: comp.box_props.margin[0],
        right: comp.box_props.margin[1],
        bottom: comp.box_props.margin[2],
        left: comp.box_props.margin[3],
    };
    apply_edge_overrides(comp, "margin", len_ctx, &mut margin);

    let mut padding = EdgeSizes {
        top: comp.box_props.padding[0],
        right: comp.box_props.padding[1],
        bottom: comp.box_props.padding[2],
        left: comp.box_props.padding[3],
    };
    apply_edge_overrides(comp, "padding", len_ctx, &mut padding);

    let mut border = EdgeSizes::default();
    if let Some(bw) = comp
        .get_property("border-width")
        .and_then(|v| eval_length_px(v, len_ctx))
    {
        border = EdgeSizes {
            top: bw,
            right: bw,
            bottom: bw,
            left: bw,
        };
    }
    if let Some(sh) = comp.get_property("border")
        && let Some(bw) = sh
            .split_ascii_whitespace()
            .find_map(|tok| eval_length_px(tok, len_ctx))
    {
        border = EdgeSizes {
            top: bw,
            right: bw,
            bottom: bw,
            left: bw,
        };
    }
    apply_border_edge_overrides(comp, len_ctx, &mut border);

    let (row_gap, column_gap) = parse_gaps(comp, len_ctx);
    let (flex_grow, flex_shrink, flex_basis) = parse_flex_shorthand_and_longhands(comp, len_ctx);

    LayoutStyle {
        display,
        position: comp.box_props.position,
        box_sizing: if comp
            .get_property("box-sizing")
            .is_some_and(|v| v.eq_ignore_ascii_case("border-box"))
        {
            BoxSizing::BorderBox
        } else {
            BoxSizing::ContentBox
        },
        float: match comp
            .get_property("float")
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("left") => FloatSide::Left,
            Some("right") => FloatSide::Right,
            _ => FloatSide::None,
        },
        clear: match comp
            .get_property("clear")
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("left") => ClearSide::Left,
            Some("right") => ClearSide::Right,
            Some("both") => ClearSide::Both,
            _ => ClearSide::None,
        },
        overflow: match comp
            .get_property("overflow")
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("hidden") => OverflowMode::Hidden,
            Some("scroll") => OverflowMode::Scroll,
            Some("auto") => OverflowMode::Auto,
            Some("clip") => OverflowMode::Clip,
            _ => OverflowMode::Visible,
        },
        pointer_events_none: comp
            .get_property("pointer-events")
            .is_some_and(|v| v.eq_ignore_ascii_case("none")),
        z_index: comp.box_props.z_index,
        opacity: comp.box_props.opacity,
        width: comp.box_props.width,
        height: comp.box_props.height,
        min_width: comp
            .get_property("min-width")
            .and_then(|v| eval_length_px(v, len_ctx)),
        max_width: comp
            .get_property("max-width")
            .and_then(|v| eval_length_px(v, len_ctx)),
        min_height: comp
            .get_property("min-height")
            .and_then(|v| eval_length_px(v, len_ctx)),
        max_height: comp
            .get_property("max-height")
            .and_then(|v| eval_length_px(v, len_ctx)),
        aspect_ratio: comp
            .get_property("aspect-ratio")
            .and_then(parse_aspect_ratio),
        margin,
        padding,
        border,
        inset_top: comp
            .get_property("top")
            .and_then(|v| eval_length_px(v, len_ctx)),
        inset_right: comp
            .get_property("right")
            .and_then(|v| eval_length_px(v, len_ctx)),
        inset_bottom: comp
            .get_property("bottom")
            .and_then(|v| eval_length_px(v, len_ctx)),
        inset_left: comp
            .get_property("left")
            .and_then(|v| eval_length_px(v, len_ctx)),
        font_size: comp.inherited.font_size,
        font_weight: comp.inherited.font_weight,
        line_height: comp.inherited.line_height,
        white_space: match comp
            .get_property("white-space")
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("nowrap") => WhiteSpace::NoWrap,
            Some("pre") => WhiteSpace::Pre,
            Some("pre-wrap") => WhiteSpace::PreWrap,
            _ => WhiteSpace::Normal,
        },
        text_overflow: if comp
            .get_property("text-overflow")
            .is_some_and(|v| v.eq_ignore_ascii_case("ellipsis"))
        {
            TextOverflow::Ellipsis
        } else {
            TextOverflow::Clip
        },
        flex_direction: match comp
            .get_property("flex-direction")
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("row-reverse") => FlexDirection::RowReverse,
            Some("column") => FlexDirection::Column,
            Some("column-reverse") => FlexDirection::ColumnReverse,
            _ => FlexDirection::Row,
        },
        flex_wrap: if comp
            .get_property("flex-wrap")
            .is_some_and(|v| v.eq_ignore_ascii_case("wrap"))
        {
            FlexWrap::Wrap
        } else {
            FlexWrap::NoWrap
        },
        justify_content: match comp
            .get_property("justify-content")
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("flex-end" | "end") => JustifyContent::FlexEnd,
            Some("center") => JustifyContent::Center,
            Some("space-between") => JustifyContent::SpaceBetween,
            Some("space-around") => JustifyContent::SpaceAround,
            Some("space-evenly") => JustifyContent::SpaceEvenly,
            _ => JustifyContent::FlexStart,
        },
        align_items: parse_align(comp.get_property("align-items")).unwrap_or(AlignItems::Stretch),
        align_self: parse_align(comp.get_property("align-self")),
        flex_grow,
        flex_shrink,
        flex_basis,
        order: comp
            .get_property("order")
            .and_then(|v| v.trim().parse::<i32>().ok())
            .unwrap_or(0),
        row_gap,
        column_gap,
        grid_template_columns: comp
            .get_property("grid-template-columns")
            .map(|v| parse_track_list(v, len_ctx))
            .unwrap_or_default(),
        grid_template_rows: comp
            .get_property("grid-template-rows")
            .map(|v| parse_track_list(v, len_ctx))
            .unwrap_or_default(),
        grid_template_areas: comp
            .get_property("grid-template-areas")
            .map(parse_template_areas)
            .unwrap_or_default(),
        grid_placement: parse_grid_placement(comp),
    }
}

fn apply_edge_overrides(
    comp: &ComputedStyle,
    prefix: &str,
    ctx: LengthContext,
    edges: &mut EdgeSizes,
) {
    if let Some(v) = comp
        .get_property(&format!("{prefix}-top"))
        .and_then(|s| eval_length_px(s, ctx))
    {
        edges.top = v;
    }
    if let Some(v) = comp
        .get_property(&format!("{prefix}-right"))
        .and_then(|s| eval_length_px(s, ctx))
    {
        edges.right = v;
    }
    if let Some(v) = comp
        .get_property(&format!("{prefix}-bottom"))
        .and_then(|s| eval_length_px(s, ctx))
    {
        edges.bottom = v;
    }
    if let Some(v) = comp
        .get_property(&format!("{prefix}-left"))
        .and_then(|s| eval_length_px(s, ctx))
    {
        edges.left = v;
    }
}

fn apply_border_edge_overrides(comp: &ComputedStyle, ctx: LengthContext, edges: &mut EdgeSizes) {
    if let Some(v) = comp
        .get_property("border-top-width")
        .and_then(|s| eval_length_px(s, ctx))
    {
        edges.top = v;
    }
    if let Some(v) = comp
        .get_property("border-right-width")
        .and_then(|s| eval_length_px(s, ctx))
    {
        edges.right = v;
    }
    if let Some(v) = comp
        .get_property("border-bottom-width")
        .and_then(|s| eval_length_px(s, ctx))
    {
        edges.bottom = v;
    }
    if let Some(v) = comp
        .get_property("border-left-width")
        .and_then(|s| eval_length_px(s, ctx))
    {
        edges.left = v;
    }
}

fn parse_gaps(comp: &ComputedStyle, ctx: LengthContext) -> (f32, f32) {
    let mut row = 0.0_f32;
    let mut col = 0.0_f32;
    if let Some(gap) = comp.get_property("gap") {
        let parts: Vec<f32> = gap
            .split_ascii_whitespace()
            .filter_map(|p| eval_length_px(p, ctx))
            .collect();
        match parts.as_slice() {
            [both] => {
                row = *both;
                col = *both;
            }
            [r, c, ..] => {
                row = *r;
                col = *c;
            }
            _ => {}
        }
    }
    if let Some(rg) = comp
        .get_property("row-gap")
        .and_then(|s| eval_length_px(s, ctx))
    {
        row = rg;
    }
    if let Some(cg) = comp
        .get_property("column-gap")
        .and_then(|s| eval_length_px(s, ctx))
    {
        col = cg;
    }
    (row.max(0.0), col.max(0.0))
}

fn parse_flex_shorthand_and_longhands(
    comp: &ComputedStyle,
    ctx: LengthContext,
) -> (f32, f32, Option<f32>) {
    let mut grow = 0.0_f32;
    let mut shrink = 1.0_f32;
    let mut basis: Option<f32> = None;

    if let Some(sh) = comp.get_property("flex") {
        let parts: Vec<&str> = sh.split_ascii_whitespace().collect();
        match parts.as_slice() {
            ["none"] => {
                grow = 0.0;
                shrink = 0.0;
            }
            ["auto"] => {
                grow = 1.0;
                shrink = 1.0;
            }
            [one] => {
                if let Ok(g) = one.parse::<f32>() {
                    grow = g.max(0.0);
                    shrink = 1.0;
                    basis = Some(0.0);
                } else {
                    basis = eval_length_px(one, ctx);
                }
            }
            [g, s] => {
                grow = g.parse::<f32>().unwrap_or(0.0).max(0.0);
                if let Ok(sh_v) = s.parse::<f32>() {
                    shrink = sh_v.max(0.0);
                } else {
                    basis = eval_length_px(s, ctx);
                }
            }
            [g, s, b, ..] => {
                grow = g.parse::<f32>().unwrap_or(0.0).max(0.0);
                shrink = s.parse::<f32>().unwrap_or(1.0).max(0.0);
                basis = eval_length_px(b, ctx);
            }
            _ => {}
        }
    }

    if let Some(g) = comp
        .get_property("flex-grow")
        .and_then(|s| s.trim().parse::<f32>().ok())
    {
        grow = g.max(0.0);
    }
    if let Some(s) = comp
        .get_property("flex-shrink")
        .and_then(|s| s.trim().parse::<f32>().ok())
    {
        shrink = s.max(0.0);
    }
    if let Some(b) = comp.get_property("flex-basis")
        && !b.eq_ignore_ascii_case("auto")
    {
        basis = eval_length_px(b, ctx);
    }
    (grow, shrink, basis)
}

fn parse_align(val: Option<&str>) -> Option<AlignItems> {
    match val?.trim().to_ascii_lowercase().as_str() {
        "stretch" => Some(AlignItems::Stretch),
        "flex-start" | "start" => Some(AlignItems::FlexStart),
        "flex-end" | "end" => Some(AlignItems::FlexEnd),
        "center" => Some(AlignItems::Center),
        _ => None,
    }
}

fn parse_aspect_ratio(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    if let Some((w, h)) = trimmed.split_once('/') {
        let wn = w.trim().parse::<f32>().ok()?;
        let hn = h.trim().parse::<f32>().ok()?;
        if wn > 0.0 && hn > 0.0 {
            return Some(wn / hn);
        }
        return None;
    }
    let r = trimmed.parse::<f32>().ok()?;
    (r > 0.0).then_some(r)
}

/// Parses CSS Grid track lists (`100px 1fr repeat(2, minmax(50px, 1fr))`).
#[must_use]
pub fn parse_track_list(raw: &str, ctx: LengthContext) -> Vec<TrackSize> {
    let tokens = split_track_tokens(raw);
    let mut out = Vec::new();
    for tok in tokens {
        let lower = tok.to_ascii_lowercase();
        if let Some(inner) = lower
            .strip_prefix("repeat(")
            .and_then(|s| s.strip_suffix(')'))
        {
            if let Some((count_str, pattern)) = inner.split_once(',') {
                let count = count_str.trim().parse::<usize>().unwrap_or(1).min(64);
                let sub = parse_track_list(pattern, ctx);
                for _ in 0..count {
                    out.extend(sub.iter().cloned());
                }
            }
        } else if let Some(track) = parse_single_track(&lower, ctx) {
            out.push(track);
        }
    }
    out
}

fn parse_single_track(tok: &str, ctx: LengthContext) -> Option<TrackSize> {
    let s = tok.trim();
    if s == "auto" {
        return Some(TrackSize::Auto);
    }
    if let Some(inner) = s.strip_prefix("minmax(").and_then(|r| r.strip_suffix(')'))
        && let Some((a, b)) = inner.split_once(',')
    {
        let lo = parse_single_track(a, ctx)?;
        let hi = parse_single_track(b, ctx)?;
        return Some(TrackSize::MinMax(Box::new(lo), Box::new(hi)));
    }
    if let Some(fr) = s.strip_suffix("fr") {
        return fr.parse::<f32>().ok().map(|v| TrackSize::Fr(v.max(0.0)));
    }
    if let Some(pct) = s.strip_suffix('%') {
        return pct.parse::<f32>().ok().map(TrackSize::Percent);
    }
    eval_length_px(s, ctx).map(TrackSize::Px)
}

fn split_track_tokens(raw: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut paren = 0_u32;
    for (idx, ch) in raw.char_indices() {
        match ch {
            '(' => {
                if start.is_none() {
                    start = Some(idx);
                }
                paren += 1;
            }
            ')' => paren = paren.saturating_sub(1),
            c if c.is_ascii_whitespace() && paren == 0 => {
                if let Some(s) = start.take() {
                    out.push(&raw[s..idx]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(idx);
                }
            }
        }
    }
    if let Some(s) = start {
        out.push(&raw[s..]);
    }
    out
}

fn parse_template_areas(raw: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut in_quote: Option<char> = None;
    let mut current = String::new();
    for ch in raw.chars() {
        if let Some(q) = in_quote {
            if ch == q {
                let cols: Vec<String> = current
                    .split_ascii_whitespace()
                    .map(str::to_owned)
                    .collect();
                if !cols.is_empty() {
                    rows.push(cols);
                }
                current.clear();
                in_quote = None;
            } else {
                current.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            in_quote = Some(ch);
        }
    }
    rows
}

fn parse_grid_placement(comp: &ComputedStyle) -> GridPlacement {
    let area = comp
        .get_property("grid-area")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"));
    let (col_start, col_span) = comp
        .get_property("grid-column")
        .map_or((None, 1), parse_grid_line_spec);
    let (row_start, row_span) = comp
        .get_property("grid-row")
        .map_or((None, 1), parse_grid_line_spec);
    GridPlacement {
        area,
        col_start,
        col_span,
        row_start,
        row_span,
    }
}

fn parse_grid_line_spec(raw: &str) -> (Option<usize>, usize) {
    let trimmed = raw.trim();
    if let Some((lhs, rhs)) = trimmed.split_once('/') {
        let start = lhs
            .trim()
            .parse::<usize>()
            .ok()
            .and_then(|v| v.checked_sub(1));
        let rhs_t = rhs.trim();
        let span = if let Some(sp) = rhs_t.strip_prefix("span ") {
            sp.trim().parse::<usize>().unwrap_or(1).max(1)
        } else if let (Some(st), Ok(end)) = (start, rhs_t.parse::<usize>()) {
            end.saturating_sub(st + 1).max(1)
        } else {
            1
        };
        (start, span)
    } else if let Some(sp) = trimmed.strip_prefix("span ") {
        (None, sp.trim().parse::<usize>().unwrap_or(1).max(1))
    } else {
        (
            trimmed.parse::<usize>().ok().and_then(|v| v.checked_sub(1)),
            1,
        )
    }
}
