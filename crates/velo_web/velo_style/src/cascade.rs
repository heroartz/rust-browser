//! CSS Cascade Level 5 resolver:
//! - Origin + `@layer` ordering (with `!important` layer inversion) + specificity + source order
//! - `@media` and `@supports` conditional evaluation
//! - Inherited Custom Properties (`--*`) + `var()` cycle detection -> guaranteed-invalid (`unset`)
//! - Copy-on-Write `Arc<InheritedProps>` + `Arc<BoxProps>` style records

use crate::selector::{
    AncestorBloom, ElementState, PseudoElement, RuleIndex, Selector, ShadowContext, Specificity,
    matches_selector, parse_selector_list,
};
use crate::syntax::{
    Declaration, FontFaceRule, Rule, Stylesheet, parse_declaration_list, parse_stylesheet,
};
use crate::values::{
    LengthContext, Rgba, eval_length_px, parse_color, resolve_var_expression, split_value_tokens,
};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;
use velo_dom::{Document, NodeData, NodeId};

/// CSS stylesheet origin per CSS Cascade Level 5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum StyleOrigin {
    UserAgent = 0,
    User = 1,
    Author = 2,
}

/// A stylesheet paired with its cascade origin.
#[derive(Debug, Clone)]
pub struct OriginStylesheet {
    pub origin: StyleOrigin,
    pub sheet: Stylesheet,
}

/// Media environment used to evaluate `@media` rules.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaContext {
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub prefers_dark: bool,
}

impl Default for MediaContext {
    fn default() -> Self {
        Self {
            viewport_width: 1280.0,
            viewport_height: 720.0,
            prefers_dark: false,
        }
    }
}

/// Core CSS `display` values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Display {
    None,
    #[default]
    Inline,
    Block,
    InlineBlock,
    Flex,
    Grid,
    Contents,
}

/// Core CSS `position` values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Position {
    #[default]
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

/// Inherited style properties shared via Copy-on-Write `Arc`.
#[derive(Debug, Clone, PartialEq)]
pub struct InheritedProps {
    pub color: Rgba,
    pub font_size: f32,
    pub font_weight: u16,
    pub line_height: f32,
    /// `normal` and unitless values scale with each descendant's own font size.
    pub line_height_scales: bool,
}

impl Default for InheritedProps {
    fn default() -> Self {
        Self {
            color: Rgba::BLACK,
            font_size: 16.0,
            font_weight: 400,
            line_height: 19.2,
            line_height_scales: true,
        }
    }
}

/// Non-inherited (reset) box properties shared via Copy-on-Write `Arc`.
#[derive(Debug, Clone, PartialEq)]
pub struct BoxProps {
    pub display: Display,
    pub position: Position,
    pub background_color: Rgba,
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub margin: [f32; 4],
    pub padding: [f32; 4],
    pub opacity: f32,
    pub z_index: Option<i32>,
}

impl Default for BoxProps {
    fn default() -> Self {
        Self {
            display: Display::Inline,
            position: Position::Static,
            background_color: Rgba::TRANSPARENT,
            width: None,
            height: None,
            margin: [0.0; 4],
            padding: [0.0; 4],
            opacity: 1.0,
            z_index: None,
        }
    }
}

/// Resolved style for a single DOM node (with CoW inherited/reset halves + custom properties).
#[derive(Debug, Clone)]
pub struct ComputedStyle {
    pub inherited: Arc<InheritedProps>,
    pub box_props: Arc<BoxProps>,
    /// Shared with the parent until an element declares its own `--*` properties; design
    /// systems define thousands of them on `:root`.
    pub custom_properties: Arc<HashMap<String, String>>,
    pub properties: HashMap<String, String>,
    pub before: Option<Box<ComputedStyle>>,
    pub after: Option<Box<ComputedStyle>>,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            inherited: Arc::new(InheritedProps::default()),
            box_props: Arc::new(BoxProps::default()),
            custom_properties: Arc::default(),
            properties: HashMap::new(),
            before: None,
            after: None,
        }
    }
}

impl ComputedStyle {
    /// Returns the resolved string value for a standard property if declared.
    #[must_use]
    pub fn get_property(&self, name: &str) -> Option<&str> {
        self.properties.get(name).map(String::as_str)
    }

    /// Returns the raw value of a custom property (`--name`) if present on this element or inherited.
    #[must_use]
    pub fn get_custom_property(&self, name: &str) -> Option<&str> {
        self.custom_properties.get(name).map(String::as_str)
    }
}

/// Computed style map for an entire `Document` plus collected `@font-face` rules.
#[derive(Debug, Default)]
pub struct StyleTree {
    pub styles: HashMap<NodeId, ComputedStyle>,
    pub font_faces: Vec<FontFaceRule>,
}

impl StyleTree {
    #[must_use]
    pub fn get(&self, node: NodeId) -> Option<&ComputedStyle> {
        self.styles.get(&node)
    }
}

#[derive(Debug, Clone)]
struct IndexedRule {
    selector: Selector,
    declarations: Arc<Vec<Declaration>>,
    origin: StyleOrigin,
    layer_rank: Option<u32>,
    source_order: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CascadeKey {
    important: bool,
    origin: StyleOrigin,
    layer_rank: Option<u32>,
    inline_style: bool,
    specificity: Specificity,
    source_order: u32,
}

impl Ord for CascadeKey {
    fn cmp(&self, other: &Self) -> Ordering {
        // 1. `!important` beats normal declarations.
        match self.important.cmp(&other.important) {
            Ordering::Equal => {}
            ord => return ord,
        }

        // 2. Origin precedence (inverted for `!important`).
        let origin_ord = if self.important {
            other.origin.cmp(&self.origin)
        } else {
            self.origin.cmp(&other.origin)
        };
        if origin_ord != Ordering::Equal {
            return origin_ord;
        }

        // 3. Inline `style=""` beats stylesheet rules in the same origin.
        match self.inline_style.cmp(&other.inline_style) {
            Ordering::Equal => {}
            ord => return ord,
        }

        // 4. `@layer` precedence (CSS Cascade L5):
        //    Normal: layered(0) < layered(1) < ... < unlayered(None).
        //    !important: unlayered(None) < ... < layered(1) < layered(0).
        let layer_ord = compare_layers(self.layer_rank, other.layer_rank, self.important);
        if layer_ord != Ordering::Equal {
            return layer_ord;
        }

        // 5. Selector specificity, then source order.
        self.specificity
            .cmp(&other.specificity)
            .then_with(|| self.source_order.cmp(&other.source_order))
    }
}

impl PartialOrd for CascadeKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_layers(a: Option<u32>, b: Option<u32>, important: bool) -> Ordering {
    let normal_ord = match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => x.cmp(&y),
    };
    if important {
        normal_ord.reverse()
    } else {
        normal_ord
    }
}

/// Evaluates stylesheets against a `velo_dom::Document` using bucketed rules & Bloom filtering.
pub struct StyleResolver {
    index: RuleIndex<IndexedRule>,
    font_faces: Vec<FontFaceRule>,
    media: MediaContext,
    next_order: u32,
    layer_tables: [HashMap<String, u32>; 3],
    anon_layer_counter: u32,
}

impl StyleResolver {
    #[must_use]
    pub fn new(sheets: &[OriginStylesheet], media: MediaContext) -> Self {
        let mut resolver = Self {
            index: RuleIndex::new(),
            font_faces: Vec::new(),
            media,
            next_order: 0,
            layer_tables: [HashMap::new(), HashMap::new(), HashMap::new()],
            anon_layer_counter: 0,
        };
        for os in sheets {
            resolver.ingest_rules(&os.sheet.rules, os.origin, None);
        }
        resolver
    }

    fn register_layer(&mut self, origin: StyleOrigin, name: &str) -> u32 {
        let table = &mut self.layer_tables[origin as usize];
        if let Some(&rank) = table.get(name) {
            return rank;
        }
        let rank = table.len() as u32;
        table.insert(name.to_owned(), rank);
        rank
    }

    fn ingest_rules(&mut self, rules: &[Rule], origin: StyleOrigin, current_layer: Option<&str>) {
        for rule in rules {
            match rule {
                Rule::LayerOrder(names) => {
                    for name in names {
                        let full = qualify_layer(current_layer, name);
                        let _ = self.register_layer(origin, &full);
                    }
                }
                Rule::LayerBlock { name, rules: inner } => {
                    let seg = if let Some(n) = name {
                        n.clone()
                    } else {
                        self.anon_layer_counter += 1;
                        format!("__anon_{}", self.anon_layer_counter)
                    };
                    let full = qualify_layer(current_layer, &seg);
                    let _ = self.register_layer(origin, &full);
                    self.ingest_rules(inner, origin, Some(&full));
                }
                Rule::Media {
                    condition,
                    rules: inner,
                } => {
                    if evaluate_media_query(condition, self.media) {
                        self.ingest_rules(inner, origin, current_layer);
                    }
                }
                Rule::Supports {
                    condition,
                    rules: inner,
                } => {
                    if evaluate_supports_query(condition) {
                        self.ingest_rules(inner, origin, current_layer);
                    }
                }
                Rule::FontFace(ff) => {
                    self.font_faces.push(ff.clone());
                }
                Rule::Style(sr) => {
                    let layer_rank = current_layer.map(|name| self.register_layer(origin, name));
                    let decls = Arc::new(sr.declarations.clone());
                    for selector in parse_selector_list(&sr.selector_text) {
                        self.next_order += 1;
                        let item = IndexedRule {
                            selector: selector.clone(),
                            declarations: Arc::clone(&decls),
                            origin,
                            layer_rank,
                            source_order: self.next_order,
                        };
                        self.index.insert(&selector, item);
                    }
                }
            }
        }
    }

    /// Computes cascaded styles for every element in `doc`.
    #[must_use]
    pub fn resolve_document<S: std::hash::BuildHasher>(
        &self,
        doc: &Document,
        states: &HashMap<NodeId, ElementState, S>,
    ) -> StyleTree {
        let mut tree = StyleTree {
            styles: HashMap::new(),
            font_faces: self.font_faces.clone(),
        };
        let root_default = ComputedStyle::default();
        self.walk_node(
            doc,
            doc.root,
            &root_default,
            16.0,
            AncestorBloom::empty(),
            states,
            &mut tree,
        );
        tree
    }

    fn walk_node<S: std::hash::BuildHasher>(
        &self,
        doc: &Document,
        node: NodeId,
        parent_style: &ComputedStyle,
        root_font_size: f32,
        ancestor_bloom: AncestorBloom,
        states: &HashMap<NodeId, ElementState, S>,
        tree: &mut StyleTree,
    ) {
        if let Some(sr_id) = doc.shadow_root(node) {
            let shadow_sheets = extract_shadow_stylesheets(doc, sr_id);
            let shadow_resolver = Self::new(&shadow_sheets, self.media);
            let host_style = self.compute_element_style_with_shadow(
                doc,
                node,
                parent_style,
                root_font_size,
                ancestor_bloom,
                states,
                Some((
                    &shadow_resolver,
                    ShadowContext {
                        is_shadow_host: true,
                        is_slotted: false,
                    },
                )),
            );
            let rfs = if doc.tag_name(node) == Some("html") {
                host_style.inherited.font_size
            } else {
                root_font_size
            };
            tree.styles.insert(node, host_style.clone());
            tree.font_faces
                .extend(shadow_resolver.font_faces.iter().cloned());

            let host_bloom = ancestor_bloom.with_element(doc, node);
            shadow_resolver.walk_shadow_subtree(
                doc,
                sr_id,
                &host_style,
                rfs,
                AncestorBloom::empty(),
                host_bloom,
                states,
                self,
                tree,
            );
            return;
        }

        let (my_style, next_bloom, next_root_fs) = match &doc.node(node).data {
            NodeData::Element(_) => {
                let style = self.compute_element_style_with_shadow(
                    doc,
                    node,
                    parent_style,
                    root_font_size,
                    ancestor_bloom,
                    states,
                    None,
                );
                let rfs = if doc.tag_name(node) == Some("html") {
                    style.inherited.font_size
                } else {
                    root_font_size
                };
                let child_bloom = ancestor_bloom.with_element(doc, node);
                tree.styles.insert(node, style.clone());
                (Some(style), child_bloom, rfs)
            }
            _ => (None, ancestor_bloom, root_font_size),
        };

        let inherited_for_children = my_style.as_ref().unwrap_or(parent_style);
        let mut cur = doc.node(node).first_child;
        while let Some(child) = cur {
            self.walk_node(
                doc,
                child,
                inherited_for_children,
                next_root_fs,
                next_bloom,
                states,
                tree,
            );
            cur = doc.node(child).next_sibling;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_shadow_subtree<S: std::hash::BuildHasher>(
        &self,
        doc: &Document,
        node: NodeId,
        parent_style: &ComputedStyle,
        root_font_size: f32,
        shadow_bloom: AncestorBloom,
        outer_host_bloom: AncestorBloom,
        states: &HashMap<NodeId, ElementState, S>,
        outer_resolver: &Self,
        tree: &mut StyleTree,
    ) {
        if let Some(nested_sr) = doc.shadow_root(node) {
            let nested_sheets = extract_shadow_stylesheets(doc, nested_sr);
            let nested_resolver = Self::new(&nested_sheets, self.media);
            let host_style = self.compute_element_style_with_shadow(
                doc,
                node,
                parent_style,
                root_font_size,
                shadow_bloom,
                states,
                Some((
                    &nested_resolver,
                    ShadowContext {
                        is_shadow_host: true,
                        is_slotted: false,
                    },
                )),
            );
            tree.styles.insert(node, host_style.clone());
            let next_bloom = shadow_bloom.with_element(doc, node);
            nested_resolver.walk_shadow_subtree(
                doc,
                nested_sr,
                &host_style,
                root_font_size,
                AncestorBloom::empty(),
                next_bloom,
                states,
                self,
                tree,
            );
            return;
        }

        let (my_style, next_bloom) = match &doc.node(node).data {
            NodeData::Element(_) => {
                let style = self.compute_element_style_with_shadow(
                    doc,
                    node,
                    parent_style,
                    root_font_size,
                    shadow_bloom,
                    states,
                    None,
                );
                let child_bloom = shadow_bloom.with_element(doc, node);
                tree.styles.insert(node, style.clone());
                (Some(style), child_bloom)
            }
            _ => (None, shadow_bloom),
        };

        let inherited_for_children = my_style.as_ref().unwrap_or(parent_style);

        // `<slot>` inside a ShadowRoot distributes assigned light-DOM children (applying `::slotted()`)
        // or falls back to its shadow DOM children when empty.
        if doc.tag_name(node) == Some("slot") {
            let assigned = doc.assigned_nodes(node, false);
            if !assigned.is_empty() {
                for slotted in assigned {
                    if matches!(doc.node(slotted).data, NodeData::Element(_)) {
                        let slotted_style = outer_resolver.compute_element_style_with_shadow(
                            doc,
                            slotted,
                            inherited_for_children,
                            root_font_size,
                            outer_host_bloom,
                            states,
                            Some((
                                self,
                                ShadowContext {
                                    is_shadow_host: false,
                                    is_slotted: true,
                                },
                            )),
                        );
                        let slotted_bloom = outer_host_bloom.with_element(doc, slotted);
                        tree.styles.insert(slotted, slotted_style.clone());
                        if let Some(child_sr) = doc.shadow_root(slotted) {
                            let child_sheets = extract_shadow_stylesheets(doc, child_sr);
                            let child_resolver = Self::new(&child_sheets, self.media);
                            // Also apply `:host` rules from slotted element's own shadow tree
                            let merged_host = outer_resolver.compute_element_style_with_shadow(
                                doc,
                                slotted,
                                inherited_for_children,
                                root_font_size,
                                outer_host_bloom,
                                states,
                                Some((
                                    &child_resolver,
                                    ShadowContext {
                                        is_shadow_host: true,
                                        is_slotted: false,
                                    },
                                )),
                            );
                            tree.styles.insert(slotted, merged_host.clone());
                            child_resolver.walk_shadow_subtree(
                                doc,
                                child_sr,
                                &merged_host,
                                root_font_size,
                                AncestorBloom::empty(),
                                slotted_bloom,
                                states,
                                outer_resolver,
                                tree,
                            );
                        } else {
                            let mut c = doc.node(slotted).first_child;
                            while let Some(child) = c {
                                outer_resolver.walk_node(
                                    doc,
                                    child,
                                    &slotted_style,
                                    root_font_size,
                                    slotted_bloom,
                                    states,
                                    tree,
                                );
                                c = doc.node(child).next_sibling;
                            }
                        }
                    }
                }
                return;
            }
        }

        let mut cur = doc.node(node).first_child;
        while let Some(child) = cur {
            self.walk_shadow_subtree(
                doc,
                child,
                inherited_for_children,
                root_font_size,
                next_bloom,
                outer_host_bloom,
                states,
                outer_resolver,
                tree,
            );
            cur = doc.node(child).next_sibling;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_element_style_with_shadow<S: std::hash::BuildHasher>(
        &self,
        doc: &Document,
        node: NodeId,
        parent: &ComputedStyle,
        root_font_size: f32,
        ancestor_bloom: AncestorBloom,
        states: &HashMap<NodeId, ElementState, S>,
        extra_shadow: Option<(&Self, ShadowContext)>,
    ) -> ComputedStyle {
        let candidates = self.index.candidates(doc, node);
        let mut normal_winners: HashMap<&str, (CascadeKey, &str)> = HashMap::new();
        let mut before_winners: HashMap<&str, (CascadeKey, &str)> = HashMap::new();
        let mut after_winners: HashMap<&str, (CascadeKey, &str)> = HashMap::new();

        for rule in candidates {
            if !matches_selector(
                doc,
                node,
                &rule.selector,
                ancestor_bloom,
                states,
                ShadowContext::default(),
            ) {
                continue;
            }
            let target_map = match &rule.selector.pseudo_element {
                Some(PseudoElement::Before) => &mut before_winners,
                Some(PseudoElement::After) => &mut after_winners,
                None | Some(PseudoElement::Slotted(_)) => &mut normal_winners,
            };
            for decl in rule.declarations.iter() {
                let key = CascadeKey {
                    important: decl.important,
                    origin: rule.origin,
                    layer_rank: rule.layer_rank,
                    inline_style: false,
                    specificity: rule.selector.specificity,
                    source_order: rule.source_order,
                };
                insert_declaration(target_map, &decl.name, key, &decl.value);
            }
        }

        // Apply Shadow DOM `:host` / `:host(...)` or `::slotted(...)` rules from the shadow tree
        if let Some((shadow_res, shadow_ctx)) = extra_shadow {
            for rule in shadow_res.index.candidates(doc, node) {
                let eligible = (shadow_ctx.is_shadow_host && rule.selector.targets_host())
                    || (shadow_ctx.is_slotted && rule.selector.targets_slotted());
                if !eligible {
                    continue;
                }
                if !matches_selector(
                    doc,
                    node,
                    &rule.selector,
                    AncestorBloom::empty(),
                    states,
                    shadow_ctx,
                ) {
                    continue;
                }
                let target_map = match &rule.selector.pseudo_element {
                    Some(PseudoElement::Before) => &mut before_winners,
                    Some(PseudoElement::After) => &mut after_winners,
                    None | Some(PseudoElement::Slotted(_)) => &mut normal_winners,
                };
                for decl in rule.declarations.iter() {
                    let key = CascadeKey {
                        important: decl.important,
                        origin: rule.origin,
                        layer_rank: rule.layer_rank,
                        inline_style: false,
                        specificity: rule.selector.specificity,
                        source_order: if shadow_ctx.is_slotted {
                            u32::MAX / 2 + rule.source_order
                        } else {
                            rule.source_order
                        },
                    };
                    insert_declaration(target_map, &decl.name, key, &decl.value);
                }
            }
        }

        // Inline `style="..."` attribute declarations
        let inline_decls = doc
            .get_attribute(node, "style")
            .map(parse_declaration_list)
            .unwrap_or_default();
        let mut inline_winners: Vec<(String, CascadeKey, String)> = Vec::new();
        for (idx, decl) in inline_decls.into_iter().enumerate() {
            let key = CascadeKey {
                important: decl.important,
                origin: StyleOrigin::Author,
                layer_rank: None,
                inline_style: true,
                specificity: Specificity(0, 0, 0),
                source_order: u32::MAX - 10_000 + idx as u32,
            };
            for (longhand, value) in expand_box_shorthand(&decl.name, &decl.value) {
                inline_winners.push((longhand.to_owned(), key, value.to_owned()));
            }
            inline_winners.push((decl.name, key, decl.value));
        }

        for (name, value) in presentational_hints(doc, node) {
            let key = CascadeKey {
                important: false,
                origin: StyleOrigin::Author,
                layer_rank: None,
                inline_style: false,
                specificity: Specificity(0, 0, 0),
                source_order: 0,
            };
            inline_winners.push((name.to_owned(), key, value));
        }

        let mut merged: HashMap<String, (CascadeKey, String)> = normal_winners
            .into_iter()
            .map(|(k, (ck, v))| (k.to_owned(), (ck, v.to_owned())))
            .collect();
        for (name, key, value) in inline_winners {
            let replace = merged.get(&name).is_none_or(|(old, _)| key >= *old);
            if replace {
                merged.insert(name, (key, value));
            }
        }

        let mut style = finalize_style(
            &merged,
            parent,
            doc.tag_name(node),
            root_font_size,
            self.media,
        );

        if !before_winners.is_empty() {
            let owned: HashMap<String, (CascadeKey, String)> = before_winners
                .into_iter()
                .map(|(k, (ck, v))| (k.to_owned(), (ck, v.to_owned())))
                .collect();
            style.before = Some(Box::new(finalize_style(
                &owned,
                &style,
                None,
                root_font_size,
                self.media,
            )));
        }

        if !after_winners.is_empty() {
            let owned: HashMap<String, (CascadeKey, String)> = after_winners
                .into_iter()
                .map(|(k, (ck, v))| (k.to_owned(), (ck, v.to_owned())))
                .collect();
            style.after = Some(Box::new(finalize_style(
                &owned,
                &style,
                None,
                root_font_size,
                self.media,
            )));
        }

        style
    }
}

/// Old HTML attributes that act like author CSS of the lowest specificity.
fn presentational_hints(doc: &Document, node: NodeId) -> Vec<(&'static str, String)> {
    let mut hints = Vec::new();
    let Some(tag) = doc.tag_name(node) else {
        return hints;
    };
    let attribute = |name| doc.get_attribute(node, name).map(str::trim);
    let table_part = matches!(
        tag,
        "table" | "tr" | "td" | "th" | "tbody" | "thead" | "tfoot"
    );
    // Without a doctype, tables do not inherit the alignment around them.
    if tag == "table" && doc.quirks_mode == velo_dom::QuirksMode::Quirks {
        hints.push(("text-align", String::from("left")));
    }
    if (table_part || tag == "body")
        && let Some(color) = attribute("bgcolor")
    {
        hints.push(("background-color", color.to_owned()));
    }
    if tag == "font"
        && let Some(color) = attribute("color")
    {
        hints.push(("color", color.to_owned()));
    }
    if tag != "table"
        && (table_part || matches!(tag, "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"))
        && let Some(align) = attribute("align")
    {
        hints.push(("text-align", align.to_ascii_lowercase()));
    }
    if matches!(tag, "table" | "td" | "th")
        && let Some(width) = attribute("width")
    {
        let number = width.trim_end_matches('%');
        if number.parse::<f32>().is_ok() {
            let unit = if number.len() == width.len() {
                "px"
            } else {
                "%"
            };
            hints.push(("width", format!("{number}{unit}")));
        }
    }
    hints
}

fn insert_declaration<'a>(
    map: &mut HashMap<&'a str, (CascadeKey, &'a str)>,
    name: &'a str,
    key: CascadeKey,
    val: &'a str,
) {
    // Shorthands reset their longhands, so `* { margin: 0 }` beats an earlier `margin-top`.
    for (longhand, value) in expand_box_shorthand(name, val) {
        insert_if_wins(map, longhand, key, value);
    }
    insert_if_wins(map, name, key, val);
}

const MARGIN: [&str; 4] = ["margin-top", "margin-right", "margin-bottom", "margin-left"];
const PADDING: [&str; 4] = [
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
];
const BORDER_WIDTH: [&str; 4] = [
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
];
const BORDER_COLOR: [&str; 4] = [
    "border-top-color",
    "border-right-color",
    "border-bottom-color",
    "border-left-color",
];

/// Longhands set by a margin, padding, border or grid-template shorthand (empty for other
/// properties).
fn expand_box_shorthand<'a>(name: &str, val: &'a str) -> Vec<(&'static str, &'a str)> {
    let sides = match name {
        "margin" => MARGIN,
        "padding" => PADDING,
        "border-width" => BORDER_WIDTH,
        "border-color" => BORDER_COLOR,
        "border-style" if matches!(val.trim(), "none" | "hidden") => {
            return BORDER_WIDTH.iter().map(|&side| (side, "0")).collect();
        }
        "border" => return (0..4).flat_map(|side| border_side(side, val)).collect(),
        "border-top" => return border_side(0, val).to_vec(),
        "border-right" => return border_side(1, val).to_vec(),
        "border-bottom" => return border_side(2, val).to_vec(),
        "border-left" => return border_side(3, val).to_vec(),
        "grid-template" => {
            let (rows, columns) = val.split_once('/').unwrap_or((val, "none"));
            // Rows are either track sizes or quoted area names.
            let (areas, rows) = if rows.contains(['"', '\'']) {
                (rows, "none")
            } else {
                ("none", rows)
            };
            return vec![
                ("grid-template-rows", rows),
                ("grid-template-columns", columns),
                ("grid-template-areas", areas),
            ];
        }
        _ => return Vec::new(),
    };
    let tokens = split_value_tokens(val);
    let values = match tokens.as_slice() {
        [all] => [*all; 4],
        [v, h] => [*v, *h, *v, *h],
        [t, h, b] => [*t, *h, *b, *h],
        [t, r, b, l] => [*t, *r, *b, *l],
        _ => return Vec::new(),
    };
    sides.into_iter().zip(values).collect()
}

fn border_side(side: usize, val: &str) -> [(&'static str, &str); 2] {
    let mut width = None;
    let mut color = "currentcolor";
    let mut styled = false;
    for token in split_value_tokens(val) {
        let lower = token.to_ascii_lowercase();
        match lower.as_str() {
            "none" | "hidden" => width = Some("0"),
            "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge" | "inset" | "outset" => {
                styled = true;
            }
            "thin" => width = width.or(Some("1px")),
            "medium" => width = width.or(Some("3px")),
            "thick" => width = width.or(Some("5px")),
            _ if width.is_none()
                && (lower.starts_with(|c: char| c.is_ascii_digit() || c == '.')
                    || lower.starts_with("calc(")
                    || (lower.starts_with("var(") && !styled)) =>
            {
                width = Some(token);
            }
            _ => color = token,
        }
    }
    [
        (
            BORDER_WIDTH[side],
            width.unwrap_or(if styled { "3px" } else { "0" }),
        ),
        (BORDER_COLOR[side], color),
    ]
}

fn insert_if_wins<'a>(
    map: &mut HashMap<&'a str, (CascadeKey, &'a str)>,
    name: &'a str,
    key: CascadeKey,
    val: &'a str,
) {
    let replace = map.get(name).is_none_or(|(old, _)| key >= *old);
    if replace {
        map.insert(name, (key, val));
    }
}

fn finalize_style(
    winners: &HashMap<String, (CascadeKey, String)>,
    parent: &ComputedStyle,
    tag_name: Option<&str>,
    root_font_size: f32,
    media: MediaContext,
) -> ComputedStyle {
    // Phase 1: Custom properties inherit from parent and override locally
    let mut custom_properties = Arc::clone(&parent.custom_properties);
    for (name, (_, val)) in winners {
        if name.starts_with("--") {
            let trimmed = val.trim();
            if trimmed.eq_ignore_ascii_case("initial") {
                Arc::make_mut(&mut custom_properties).remove(name);
            } else if !trimmed.eq_ignore_ascii_case("inherit") {
                Arc::make_mut(&mut custom_properties).insert(name.clone(), trimmed.to_owned());
            }
        }
    }

    // Copy-on-Write: share parent's Arc<InheritedProps> unless an inherited property changes
    let mut inherited_arc = Arc::clone(&parent.inherited);
    let mut box_props = BoxProps {
        display: default_display_for_tag(tag_name),
        ..BoxProps::default()
    };

    // Resolve font-size first so `em` units in other properties use this element's font-size
    let mut resolved_props: HashMap<String, String> = HashMap::new();
    let parent_ctx = LengthContext {
        font_size_px: parent.inherited.font_size,
        root_font_size_px: root_font_size,
        viewport_width: media.viewport_width,
        viewport_height: media.viewport_height,
        percent_base: parent.inherited.font_size,
    };

    let shorthand_font = winners.get("font").and_then(|(key, raw)| {
        let expanded = resolve_var_expression(raw, &custom_properties).ok()?;
        Some((key, parse_font_shorthand(&expanded)?))
    });
    if let Some((key, font)) = &shorthand_font
        && winners.get("font-size").is_none_or(|(k, _)| k < key)
        && let Some(px) = eval_length_px(&font.size, parent_ctx)
    {
        let inherited = Arc::make_mut(&mut inherited_arc);
        inherited.font_size = px.max(0.0);
        inherited.font_weight = font.weight;
        inherited.line_height = px * 1.2;
        inherited.line_height_scales = true;
    } else if let Some((_, raw_fs)) = winners.get("font-size")
        && let Ok(expanded) = resolve_var_expression(raw_fs, &custom_properties)
    {
        let kw = expanded.trim().to_ascii_lowercase();
        if kw == "initial" {
            Arc::make_mut(&mut inherited_arc).font_size = InheritedProps::default().font_size;
        } else if kw != "inherit"
            && kw != "unset"
            && let Some(px) = eval_length_px(&expanded, parent_ctx)
        {
            Arc::make_mut(&mut inherited_arc).font_size = px.max(0.0);
            resolved_props.insert(String::from("font-size"), expanded);
        }
    }

    let parent_size = parent.inherited.font_size;
    if inherited_arc.line_height_scales
        && parent_size > 0.0
        && (inherited_arc.font_size - parent_size).abs() > f32::EPSILON
    {
        let ratio = parent.inherited.line_height / parent_size;
        let inherited = Arc::make_mut(&mut inherited_arc);
        inherited.line_height = inherited.font_size * ratio;
    }
    if let Some((key, font)) = &shorthand_font
        && let Some(raw) = &font.line_height
        && winners.get("line-height").is_none_or(|(k, _)| k < key)
    {
        apply_line_height(raw, parent_ctx, &mut inherited_arc);
    }

    let len_ctx = LengthContext {
        font_size_px: inherited_arc.font_size,
        root_font_size_px: root_font_size,
        viewport_width: media.viewport_width,
        viewport_height: media.viewport_height,
        percent_base: media.viewport_width,
    };

    // Resolve `color` before `background-color` so `currentcolor` sees this element's color
    if let Some((_, raw_color)) = winners.get("color")
        && let Ok(expanded) = resolve_var_expression(raw_color, &custom_properties)
    {
        let kw = expanded.trim().to_ascii_lowercase();
        if kw == "initial" {
            Arc::make_mut(&mut inherited_arc).color = InheritedProps::default().color;
            resolved_props.insert(String::from("color"), kw);
        } else if kw == "inherit" || kw == "unset" {
            // Already inherited from parent via `inherited_arc`
            resolved_props.insert(String::from("color"), kw);
        } else if let Some(rgba) = parse_color(&expanded, Some(parent.inherited.color)) {
            Arc::make_mut(&mut inherited_arc).color = rgba;
            resolved_props.insert(String::from("color"), expanded);
        }
    }

    // Apply all remaining standard declarations
    for (name, (_, raw_val)) in winners {
        if name.starts_with("--") || name == "font-size" || name == "color" {
            continue;
        }
        // The later of `background` and `background-color` decides the colour.
        if name == "background"
            && let Some((longhand, _)) = winners.get("background-color")
            && winners.get("background").is_some_and(|(k, _)| k < longhand)
        {
            if let Ok(expanded) = resolve_var_expression(raw_val, &custom_properties) {
                resolved_props.insert(name.clone(), expanded);
            }
            continue;
        }
        if name == "background-color"
            && let Some((shorthand, _)) = winners.get("background")
            && winners
                .get("background-color")
                .is_some_and(|(k, _)| k < shorthand)
        {
            continue;
        }
        let Ok(expanded) = resolve_var_expression(raw_val, &custom_properties) else {
            // Cycle or missing var() -> guaranteed-invalid -> behaves as `unset`
            apply_keyword_unset(name, parent, &mut inherited_arc, &mut box_props);
            continue;
        };
        let kw = expanded.trim().to_ascii_lowercase();
        match kw.as_str() {
            "initial" => {
                apply_keyword_initial(name, tag_name, &mut inherited_arc, &mut box_props);
                resolved_props.insert(name.clone(), kw);
                continue;
            }
            "inherit" => {
                apply_keyword_inherit(name, parent, &mut inherited_arc, &mut box_props);
                resolved_props.insert(name.clone(), kw);
                continue;
            }
            "unset" => {
                apply_keyword_unset(name, parent, &mut inherited_arc, &mut box_props);
                resolved_props.insert(name.clone(), kw);
                continue;
            }
            _ => {}
        }

        resolved_props.insert(name.clone(), expanded.clone());
        apply_typed_property(
            name,
            &expanded,
            len_ctx,
            inherited_arc.color,
            &mut inherited_arc,
            &mut box_props,
        );
    }

    ComputedStyle {
        inherited: inherited_arc,
        box_props: Arc::new(box_props),
        custom_properties,
        properties: resolved_props,
        before: None,
        after: None,
    }
}

fn apply_typed_property(
    name: &str,
    val: &str,
    len_ctx: LengthContext,
    current_color: Rgba,
    inherited: &mut Arc<InheritedProps>,
    box_props: &mut BoxProps,
) {
    let lower = val.trim().to_ascii_lowercase();
    match name {
        "display" => {
            box_props.display = match lower.as_str() {
                "none" => Display::None,
                "block" | "list-item" | "flow-root" => Display::Block,
                "inline" => Display::Inline,
                "inline-block" => Display::InlineBlock,
                "flex" => Display::Flex,
                "grid" => Display::Grid,
                "contents" => Display::Contents,
                _ => box_props.display,
            };
        }
        "position" => {
            box_props.position = match lower.as_str() {
                "static" => Position::Static,
                "relative" => Position::Relative,
                "absolute" => Position::Absolute,
                "fixed" => Position::Fixed,
                "sticky" => Position::Sticky,
                _ => box_props.position,
            };
        }
        "background-color" => {
            if let Some(c) = parse_color(val, Some(current_color)) {
                box_props.background_color = c;
            }
        }
        "background" => {
            box_props.background_color =
                background_color(val, current_color).unwrap_or(Rgba::TRANSPARENT);
        }
        "width" => {
            box_props.width = eval_length_px(val, len_ctx);
        }
        "height" => {
            box_props.height = eval_length_px(val, len_ctx);
        }
        "margin" => {
            if let Some(edges) = parse_four_edges(val, len_ctx) {
                box_props.margin = edges;
            }
        }
        "padding" => {
            if let Some(edges) = parse_four_edges(val, len_ctx) {
                box_props.padding = edges;
            }
        }
        "opacity" => {
            if let Ok(v) = lower.parse::<f32>() {
                box_props.opacity = v.clamp(0.0, 1.0);
            }
        }
        "z-index" => {
            if lower == "auto" {
                box_props.z_index = None;
            } else if let Ok(z) = lower.parse::<i32>() {
                box_props.z_index = Some(z);
            }
        }
        "font-weight" => {
            let weight = match lower.as_str() {
                "normal" => Some(400),
                "bold" | "bolder" => Some(700),
                "lighter" => Some(300),
                other => other.parse::<u16>().ok(),
            };
            if let Some(w) = weight {
                Arc::make_mut(inherited).font_weight = w;
            }
        }
        "line-height" => apply_line_height(val, len_ctx, inherited),
        _ => {}
    }
}

fn apply_line_height(raw: &str, ctx: LengthContext, inherited: &mut Arc<InheritedProps>) {
    let raw = raw.trim();
    let font_size = inherited.font_size;
    let (height, scales) = if raw.eq_ignore_ascii_case("normal") {
        (font_size * 1.2, true)
    } else if let Ok(factor) = raw.parse::<f32>() {
        (font_size * factor, true)
    } else {
        let ctx = LengthContext {
            font_size_px: font_size,
            percent_base: font_size,
            ..ctx
        };
        let Some(px) = eval_length_px(raw, ctx) else {
            return;
        };
        (px, false)
    };
    let inherited = Arc::make_mut(inherited);
    inherited.line_height = height;
    inherited.line_height_scales = scales;
}

/// Colour component of a `background` shorthand (its images are handled by the painter).
fn background_color(val: &str, current_color: Rgba) -> Option<Rgba> {
    if let Some(color) = parse_color(val, Some(current_color)) {
        return Some(color);
    }
    let mut depth = 0_i32;
    let mut start = 0;
    let mut found = None;
    for (index, c) in val.char_indices().chain([(val.len(), ' ')]) {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth == 0 && (c.is_whitespace() || c == ',') {
            let token = &val[start..index];
            if !token.is_empty() {
                found = parse_color(token, Some(current_color)).or(found);
            }
            start = index + c.len_utf8().min(val.len() - index);
        }
    }
    found
}

struct FontShorthand {
    size: String,
    line_height: Option<String>,
    weight: u16,
}

/// Splits `font: [style] [weight] size[/line-height] family` into its metric parts.
fn parse_font_shorthand(val: &str) -> Option<FontShorthand> {
    let mut weight = 400;
    for token in val.split_ascii_whitespace() {
        let lower = token.to_ascii_lowercase();
        if lower == "bold" || lower == "bolder" {
            weight = 700;
        } else if let Ok(w) = lower.parse::<u16>() {
            weight = w;
        } else if lower.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
            let (size, line_height) = lower
                .split_once('/')
                .map_or((lower.as_str(), None), |(s, l)| (s, Some(l.to_owned())));
            return Some(FontShorthand {
                size: size.to_owned(),
                line_height,
                weight,
            });
        }
    }
    None
}

fn parse_four_edges(val: &str, ctx: LengthContext) -> Option<[f32; 4]> {
    let mut vals = Vec::new();
    for part in val.split_ascii_whitespace() {
        // Layout centres the box separately; the used margin starts at zero.
        vals.push(if part.eq_ignore_ascii_case("auto") {
            0.0
        } else {
            eval_length_px(part, ctx)?
        });
    }
    match vals.as_slice() {
        [a] => Some([*a, *a, *a, *a]),
        [v, h] => Some([*v, *h, *v, *h]),
        [t, h, b] => Some([*t, *h, *b, *h]),
        [t, r, b, l] => Some([*t, *r, *b, *l]),
        _ => None,
    }
}

fn is_inherited_property(name: &str) -> bool {
    matches!(name, "color" | "font-size" | "font-weight" | "line-height")
}

fn apply_keyword_initial(
    name: &str,
    tag: Option<&str>,
    inherited: &mut Arc<InheritedProps>,
    box_props: &mut BoxProps,
) {
    let def_inh = InheritedProps::default();
    let def_box = BoxProps::default();
    match name {
        "color" => Arc::make_mut(inherited).color = def_inh.color,
        "font-size" => Arc::make_mut(inherited).font_size = def_inh.font_size,
        "font-weight" => Arc::make_mut(inherited).font_weight = def_inh.font_weight,
        "line-height" => {
            let inherited = Arc::make_mut(inherited);
            inherited.line_height = inherited.font_size * 1.2;
            inherited.line_height_scales = true;
        }
        "display" => box_props.display = default_display_for_tag(tag),
        "position" => box_props.position = def_box.position,
        "background-color" => box_props.background_color = def_box.background_color,
        "width" => box_props.width = None,
        "height" => box_props.height = None,
        "margin" => box_props.margin = [0.0; 4],
        "padding" => box_props.padding = [0.0; 4],
        "opacity" => box_props.opacity = 1.0,
        "z-index" => box_props.z_index = None,
        _ => {}
    }
}

fn apply_keyword_inherit(
    name: &str,
    parent: &ComputedStyle,
    inherited: &mut Arc<InheritedProps>,
    box_props: &mut BoxProps,
) {
    match name {
        "color" => Arc::make_mut(inherited).color = parent.inherited.color,
        "font-size" => Arc::make_mut(inherited).font_size = parent.inherited.font_size,
        "font-weight" => Arc::make_mut(inherited).font_weight = parent.inherited.font_weight,
        "line-height" => Arc::make_mut(inherited).line_height = parent.inherited.line_height,
        "display" => box_props.display = parent.box_props.display,
        "position" => box_props.position = parent.box_props.position,
        "background-color" => box_props.background_color = parent.box_props.background_color,
        "width" => box_props.width = parent.box_props.width,
        "height" => box_props.height = parent.box_props.height,
        "margin" => box_props.margin = parent.box_props.margin,
        "padding" => box_props.padding = parent.box_props.padding,
        "opacity" => box_props.opacity = parent.box_props.opacity,
        "z-index" => box_props.z_index = parent.box_props.z_index,
        _ => {}
    }
}

fn apply_keyword_unset(
    name: &str,
    parent: &ComputedStyle,
    inherited: &mut Arc<InheritedProps>,
    box_props: &mut BoxProps,
) {
    if is_inherited_property(name) {
        apply_keyword_inherit(name, parent, inherited, box_props);
    } else {
        apply_keyword_initial(name, None, inherited, box_props);
    }
}

fn default_display_for_tag(tag: Option<&str>) -> Display {
    match tag {
        Some(
            "html" | "body" | "div" | "p" | "section" | "article" | "main" | "header" | "footer"
            | "nav" | "aside" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ul" | "ol" | "li"
            | "form" | "pre" | "blockquote" | "table" | "dl" | "dt" | "dd" | "figure"
            | "figcaption" | "hr" | "fieldset" | "legend" | "address" | "center" | "details"
            | "summary" | "hgroup" | "search",
        ) => Display::Block,
        Some("slot") => Display::Contents,
        Some(
            "head" | "title" | "meta" | "link" | "style" | "script" | "template" | "noscript"
            | "datalist" | "dialog" | "base" | "param" | "source" | "track",
        ) => Display::None,
        _ => Display::Inline,
    }
}

fn extract_shadow_stylesheets(doc: &Document, shadow_root: NodeId) -> Vec<OriginStylesheet> {
    let mut sheets = Vec::new();
    collect_shadow_styles(doc, shadow_root, &mut sheets);
    sheets
}

fn collect_shadow_styles(doc: &Document, node: NodeId, out: &mut Vec<OriginStylesheet>) {
    let mut cur = doc.node(node).first_child;
    while let Some(child) = cur {
        if doc.tag_name(child) == Some("style") {
            let css = doc.text_content(child);
            out.push(OriginStylesheet {
                origin: StyleOrigin::Author,
                sheet: parse_stylesheet(&css),
            });
        } else if doc.shadow_root(child).is_none() {
            collect_shadow_styles(doc, child, out);
        }
        cur = doc.node(child).next_sibling;
    }
}

fn qualify_layer(parent: Option<&str>, child: &str) -> String {
    match parent {
        Some(p) => format!("{p}.{child}"),
        None => child.to_owned(),
    }
}

/// Evaluates common `@media` query conditions (`screen`, `all`, `min-width`, `max-width`, `prefers-color-scheme`).
#[must_use]
pub fn evaluate_media_query(condition: &str, media: MediaContext) -> bool {
    let trimmed = condition.trim();
    if trimmed.is_empty() {
        return true;
    }
    // Comma-separated media query list: true if ANY branch matches.
    trimmed
        .split(',')
        .any(|branch| eval_media_branch(branch.trim(), media))
}

fn eval_media_branch(branch: &str, media: MediaContext) -> bool {
    let lower = branch.to_ascii_lowercase();
    let (negated, rest) = match lower.strip_prefix("not ") {
        Some(r) => (true, r.trim()),
        None => (false, lower.as_str()),
    };

    let mut matched = true;
    for part in rest.split(" and ") {
        let p = part.trim();
        let ok = if p == "all" || p == "screen" {
            true
        } else if p == "print" {
            false
        } else if let Some(inner) = p.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
            eval_media_feature(inner.trim(), media)
        } else {
            false
        };
        if !ok {
            matched = false;
            break;
        }
    }
    if negated { !matched } else { matched }
}

fn eval_media_feature(feature: &str, media: MediaContext) -> bool {
    let Some((k, v)) = feature.split_once(':') else {
        return false;
    };
    let key = k.trim();
    let val = v.trim();
    let ctx = LengthContext {
        viewport_width: media.viewport_width,
        viewport_height: media.viewport_height,
        ..LengthContext::default()
    };
    match key {
        "min-width" => eval_length_px(val, ctx).is_some_and(|w| media.viewport_width >= w),
        "max-width" => eval_length_px(val, ctx).is_some_and(|w| media.viewport_width <= w),
        "min-height" => eval_length_px(val, ctx).is_some_and(|h| media.viewport_height >= h),
        "max-height" => eval_length_px(val, ctx).is_some_and(|h| media.viewport_height <= h),
        "prefers-color-scheme" => {
            (val == "dark" && media.prefers_dark) || (val == "light" && !media.prefers_dark)
        }
        _ => false,
    }
}

/// Evaluates `@supports` feature queries (`(prop: val)`, `not (...)`, `and`, `or`).
#[must_use]
pub fn evaluate_supports_query(condition: &str) -> bool {
    let lower = condition.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if let Some((a, b)) = lower.split_once(" or ") {
        return evaluate_supports_query(a) || evaluate_supports_query(b);
    }
    if let Some((a, b)) = lower.split_once(" and ") {
        return evaluate_supports_query(a) && evaluate_supports_query(b);
    }
    if let Some(rest) = lower.strip_prefix("not ") {
        return !evaluate_supports_query(rest);
    }
    let inner = lower
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(&lower)
        .trim();
    let Some((prop, val)) = inner.split_once(':') else {
        return false;
    };
    let p = prop.trim();
    let v = val.trim();
    if p.starts_with("--") {
        return !v.is_empty();
    }
    match p {
        "display" => matches!(
            v,
            "none" | "block" | "inline" | "inline-block" | "flex" | "grid" | "contents"
        ),
        "position" => matches!(v, "static" | "relative" | "absolute" | "fixed" | "sticky"),
        "color" | "background-color" => parse_color(v, Some(Rgba::BLACK)).is_some(),
        "width" | "height" | "margin" | "padding" | "font-size" => {
            eval_length_px(v, LengthContext::default()).is_some()
        }
        _ => false,
    }
}
