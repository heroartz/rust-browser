//! CSS Selectors L4 parser, specificity calculator, 64-bit ancestor Bloom filter,
//! bucketed rule index (`by_id`, `by_class`, `by_tag`, `universal`), and right-to-left matcher.

use crate::syntax::split_top_level;
use std::collections::HashMap;
use velo_dom::{Document, NodeData, NodeId};

/// CSS selector specificity tuple `(ids, classes_attrs_pseudos, tags_pseudo_elements)`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Specificity(pub u32, pub u32, pub u32);

impl Specificity {
    #[must_use]
    pub const fn add(self, other: Self) -> Self {
        Self(self.0 + other.0, self.1 + other.1, self.2 + other.2)
    }
}

/// Interactive pseudo-class state tracked per DOM element.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ElementState {
    pub hover: bool,
    pub focus: bool,
    pub active: bool,
}

/// Structural context for Shadow DOM selectors (`:host`, `::slotted()`), ready for M3.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShadowContext {
    pub is_shadow_host: bool,
    pub is_slotted: bool,
}

/// 64-bit Bloom filter summarizing tag, ID, and class hashes of an element's ancestors.
///
/// Guarantees zero false negatives: if `(bloom.0 & required_mask) != required_mask`,
/// no ancestor chain can possibly satisfy the selector.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AncestorBloom(u64);

impl AncestorBloom {
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    #[must_use]
    pub const fn bits(self) -> u64 {
        self.0
    }

    pub fn insert_tag(&mut self, tag: &str) {
        self.0 |= hash_mask(b'T', tag);
    }

    pub fn insert_id(&mut self, id: &str) {
        self.0 |= hash_mask(b'I', id);
    }

    pub fn insert_class(&mut self, class_name: &str) {
        self.0 |= hash_mask(b'C', class_name);
    }

    /// Returns a child bloom filter including all tag/id/class tokens of `node`.
    #[must_use]
    pub fn with_element(mut self, doc: &Document, node: NodeId) -> Self {
        if let Some(tag) = doc.tag_name(node) {
            self.insert_tag(tag);
        }
        if let Some(id) = doc.get_attribute(node, "id")
            && !id.is_empty()
        {
            self.insert_id(id);
        }
        if let Some(classes) = doc.get_attribute(node, "class") {
            for cls in classes.split_ascii_whitespace() {
                self.insert_class(cls);
            }
        }
        self
    }

    #[must_use]
    pub const fn might_contain_all(self, required_mask: u64) -> bool {
        (self.0 & required_mask) == required_mask
    }
}

fn fnv1a_lower(seed: u64, prefix: u8, s: &str) -> u64 {
    let mut h = seed ^ u64::from(prefix);
    h = h.wrapping_mul(0x0100_0000_01B3);
    for b in s.bytes() {
        h ^= u64::from(b.to_ascii_lowercase());
        h = h.wrapping_mul(0x0100_0000_01B3);
    }
    h
}

fn hash_mask(prefix: u8, s: &str) -> u64 {
    let h1 = fnv1a_lower(0xCBF2_9CE4_8422_2325, prefix, s);
    let h2 = fnv1a_lower(0x8422_2325_CBF2_9CE4, prefix ^ 0x5A, s);
    let bit1 = 1_u64 << (h1 & 63);
    let bit2 = 1_u64 << ((h2 >> 7) & 63);
    bit1 | bit2
}

/// Combinator linking two adjacent compound selectors (stored left-to-right).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
}

/// Attribute comparison operator (`=`, `~=`, `|=`, `^=`, `$=`, `*=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttrOp {
    Exact,
    WhitespaceWord,
    DashPrefix,
    Prefix,
    Suffix,
    Substring,
}

/// Parsed `An+B` formula for `:nth-child(...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NthFormula {
    pub step: i32,
    pub offset: i32,
}

impl NthFormula {
    /// Returns `true` when 1-based `index` satisfies `step * n + offset` for some `n >= 0`.
    #[must_use]
    pub const fn matches(self, index: i32) -> bool {
        if index <= 0 {
            return false;
        }
        if self.step == 0 {
            return index == self.offset;
        }
        let diff = index - self.offset;
        if diff % self.step != 0 {
            return false;
        }
        diff / self.step >= 0
    }
}

/// Supported pseudo-elements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PseudoElement {
    Before,
    After,
    Slotted(Box<Selector>),
}

/// Supported pseudo-classes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PseudoClass {
    Hover,
    Focus,
    Active,
    FirstChild,
    LastChild,
    OnlyChild,
    Empty,
    Root,
    /// `:link` and `:any-link`. Visited links look the same, so history cannot leak.
    Link,
    Checked,
    Disabled,
    Enabled,
    FocusWithin,
    /// Valid states this engine never enters, such as `:visited`; `:not()` still works.
    Never,
    NthChild(NthFormula),
    NthLastChild(NthFormula),
    NthOfType(NthFormula),
    NthLastOfType(NthFormula),
    Not(Vec<Selector>),
    Is(Vec<Selector>),
    Where(Vec<Selector>),
    Host(Option<Box<Selector>>),
}

/// A single simple selector inside a compound selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimpleSelector {
    Universal,
    Tag(String),
    Id(String),
    Class(String),
    AttrExists(String),
    AttrMatch {
        name: String,
        op: AttrOp,
        value: String,
        case_insensitive: bool,
    },
    Pseudo(PseudoClass),
}

/// Sequence of simple selectors applying to one element (e.g. `div.card#main:hover`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompoundSelector {
    pub parts: Vec<SimpleSelector>,
}

/// A complex CSS selector stored left-to-right with precomputed specificity & ancestor Bloom mask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    pub first: CompoundSelector,
    pub rest: Vec<(Combinator, CompoundSelector)>,
    pub pseudo_element: Option<PseudoElement>,
    pub specificity: Specificity,
    pub ancestor_bloom_mask: u64,
}

impl Selector {
    /// Rightmost compound selector (subject of right-to-left matching).
    #[must_use]
    pub fn subject(&self) -> &CompoundSelector {
        self.rest.last().map_or(&self.first, |(_, c)| c)
    }

    /// Bucket key for `RuleIndex`: prefers `#id`, then `.class`, then `tag`, else universal.
    #[must_use]
    pub fn index_key(&self) -> IndexKey<'_> {
        if let Some(PseudoElement::Slotted(inner)) = &self.pseudo_element {
            return inner.index_key();
        }
        let subj = self.subject();
        for part in &subj.parts {
            if let SimpleSelector::Id(id) = part {
                return IndexKey::Id(id);
            }
        }
        for part in &subj.parts {
            if let SimpleSelector::Class(cls) = part {
                return IndexKey::Class(cls);
            }
        }
        for part in &subj.parts {
            if let SimpleSelector::Tag(tag) = part {
                return IndexKey::Tag(tag);
            }
        }
        IndexKey::Universal
    }

    /// Returns `true` if this selector uses `:host` or `:host(...)` on its subject.
    #[must_use]
    pub fn targets_host(&self) -> bool {
        self.subject()
            .parts
            .iter()
            .any(|p| matches!(p, SimpleSelector::Pseudo(PseudoClass::Host(_))))
    }

    /// Returns `true` if this selector uses `::slotted(...)`.
    #[must_use]
    pub const fn targets_slotted(&self) -> bool {
        matches!(self.pseudo_element, Some(PseudoElement::Slotted(_)))
    }
}

/// Bucket classification for fast selector candidate lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexKey<'a> {
    Id(&'a str),
    Class(&'a str),
    Tag(&'a str),
    Universal,
}

/// Hash-bucketed rule table avoiding linear scan over unrelated rules.
#[derive(Debug, Clone)]
pub struct RuleIndex<T> {
    by_id: HashMap<String, Vec<T>>,
    by_class: HashMap<String, Vec<T>>,
    by_tag: HashMap<String, Vec<T>>,
    universal: Vec<T>,
}

impl<T> Default for RuleIndex<T> {
    fn default() -> Self {
        Self {
            by_id: HashMap::new(),
            by_class: HashMap::new(),
            by_tag: HashMap::new(),
            universal: Vec::new(),
        }
    }
}

impl<T> RuleIndex<T> {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, selector: &Selector, item: T) {
        match selector.index_key() {
            IndexKey::Id(id) => self.by_id.entry(id.to_owned()).or_default().push(item),
            IndexKey::Class(cls) => self.by_class.entry(cls.to_owned()).or_default().push(item),
            IndexKey::Tag(tag) => self
                .by_tag
                .entry(tag.to_ascii_lowercase())
                .or_default()
                .push(item),
            IndexKey::Universal => self.universal.push(item),
        }
    }

    /// Collects references to all rules whose rightmost bucket matches `node`.
    #[must_use]
    pub fn candidates<'a>(&'a self, doc: &Document, node: NodeId) -> Vec<&'a T> {
        let mut out = Vec::new();
        if let Some(id) = doc.get_attribute(node, "id")
            && let Some(bucket) = self.by_id.get(id)
        {
            out.extend(bucket.iter());
        }
        if let Some(classes) = doc.get_attribute(node, "class") {
            for cls in classes.split_ascii_whitespace() {
                if let Some(bucket) = self.by_class.get(cls) {
                    out.extend(bucket.iter());
                }
            }
        }
        if let Some(tag) = doc.tag_name(node)
            && let Some(bucket) = self.by_tag.get(&tag.to_ascii_lowercase())
        {
            out.extend(bucket.iter());
        }
        out.extend(self.universal.iter());
        out
    }
}

/// Parses a comma-separated CSS selector list. Invalid selectors in the list are dropped cleanly.
#[must_use]
pub fn parse_selector_list(input: &str) -> Vec<Selector> {
    split_top_level(input, ',')
        .into_iter()
        .filter_map(|part| parse_selector(part.trim()))
        .collect()
}

/// Parses a single complex CSS selector.
#[must_use]
pub fn parse_selector(input: &str) -> Option<Selector> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let mut pos = 0_usize;
    let mut compounds: Vec<CompoundSelector> = Vec::new();
    let mut combinators: Vec<Combinator> = Vec::new();
    let mut pseudo_element: Option<PseudoElement> = None;

    let first = parse_compound(&chars, &mut pos, &mut pseudo_element)?;
    compounds.push(first);

    loop {
        let had_ws = skip_ws(&chars, &mut pos);
        if pos >= chars.len() {
            break;
        }
        let comb = match chars[pos] {
            '>' => {
                pos += 1;
                let _ = skip_ws(&chars, &mut pos);
                Combinator::Child
            }
            '+' => {
                pos += 1;
                let _ = skip_ws(&chars, &mut pos);
                Combinator::NextSibling
            }
            '~' => {
                pos += 1;
                let _ = skip_ws(&chars, &mut pos);
                Combinator::SubsequentSibling
            }
            _ if had_ws => Combinator::Descendant,
            _ => return None,
        };
        if pseudo_element.is_some() {
            return None;
        }
        let next = parse_compound(&chars, &mut pos, &mut pseudo_element)?;
        combinators.push(comb);
        compounds.push(next);
    }

    let first_compound = compounds.remove(0);
    let rest: Vec<(Combinator, CompoundSelector)> =
        combinators.into_iter().zip(compounds).collect();

    let specificity = compute_selector_specificity(&first_compound, &rest, pseudo_element.as_ref());
    let ancestor_bloom_mask = compute_ancestor_bloom_mask(&first_compound, &rest);

    Some(Selector {
        first: first_compound,
        rest,
        pseudo_element,
        specificity,
        ancestor_bloom_mask,
    })
}

/// Matches `selector` against `node` using Bloom-filter pre-rejection + right-to-left traversal.
#[must_use]
pub fn matches_selector<S: std::hash::BuildHasher>(
    doc: &Document,
    node: NodeId,
    selector: &Selector,
    ancestor_bloom: AncestorBloom,
    states: &HashMap<NodeId, ElementState, S>,
    shadow: ShadowContext,
) -> bool {
    if !matches!(doc.node(node).data, NodeData::Element(_)) {
        return false;
    }
    if selector.ancestor_bloom_mask != 0
        && !ancestor_bloom.might_contain_all(selector.ancestor_bloom_mask)
    {
        return false;
    }

    // Build flat slice of compounds `[first, c1, c2, ...]` and combinators
    let mut chain: Vec<&CompoundSelector> = Vec::with_capacity(selector.rest.len() + 1);
    chain.push(&selector.first);
    for (_, c) in &selector.rest {
        chain.push(c);
    }

    if let Some(PseudoElement::Slotted(inner)) = &selector.pseudo_element {
        if !shadow.is_slotted {
            return false;
        }
        return matches_selector(
            doc,
            node,
            inner,
            AncestorBloom::empty(),
            states,
            ShadowContext::default(),
        );
    }

    let last_idx = chain.len() - 1;
    match_chain_rtl(doc, node, &chain, &selector.rest, last_idx, states, shadow)
}

fn match_chain_rtl<S: std::hash::BuildHasher>(
    doc: &Document,
    node: NodeId,
    chain: &[&CompoundSelector],
    rest: &[(Combinator, CompoundSelector)],
    idx: usize,
    states: &HashMap<NodeId, ElementState, S>,
    shadow: ShadowContext,
) -> bool {
    if !matches_compound(doc, node, chain[idx], states, shadow) {
        return false;
    }
    if idx == 0 {
        return true;
    }
    let comb = rest[idx - 1].0;
    match comb {
        Combinator::Child => {
            let Some(parent) = parent_element(doc, node) else {
                return false;
            };
            match_chain_rtl(doc, parent, chain, rest, idx - 1, states, shadow)
        }
        Combinator::Descendant => {
            let mut cur = parent_element(doc, node);
            while let Some(anc) = cur {
                if match_chain_rtl(doc, anc, chain, rest, idx - 1, states, shadow) {
                    return true;
                }
                cur = parent_element(doc, anc);
            }
            false
        }
        Combinator::NextSibling => {
            let Some(prev) = prev_element_sibling(doc, node) else {
                return false;
            };
            match_chain_rtl(doc, prev, chain, rest, idx - 1, states, shadow)
        }
        Combinator::SubsequentSibling => {
            let mut cur = prev_element_sibling(doc, node);
            while let Some(sib) = cur {
                if match_chain_rtl(doc, sib, chain, rest, idx - 1, states, shadow) {
                    return true;
                }
                cur = prev_element_sibling(doc, sib);
            }
            false
        }
    }
}

fn matches_compound<S: std::hash::BuildHasher>(
    doc: &Document,
    node: NodeId,
    compound: &CompoundSelector,
    states: &HashMap<NodeId, ElementState, S>,
    shadow: ShadowContext,
) -> bool {
    if !matches!(doc.node(node).data, NodeData::Element(_)) {
        return false;
    }
    let st = states.get(&node).copied().unwrap_or_default();
    for simple in &compound.parts {
        let ok = match simple {
            SimpleSelector::Universal => true,
            SimpleSelector::Tag(t) => doc
                .tag_name(node)
                .is_some_and(|actual| actual.eq_ignore_ascii_case(t)),
            SimpleSelector::Id(id) => doc.get_attribute(node, "id") == Some(id.as_str()),
            SimpleSelector::Class(cls) => doc
                .get_attribute(node, "class")
                .is_some_and(|raw| raw.split_ascii_whitespace().any(|c| c == cls)),
            SimpleSelector::AttrExists(name) => doc.get_attribute(node, name).is_some(),
            SimpleSelector::AttrMatch {
                name,
                op,
                value,
                case_insensitive,
            } => doc
                .get_attribute(node, name)
                .is_some_and(|actual| attr_matches(actual, *op, value, *case_insensitive)),
            SimpleSelector::Pseudo(pc) => matches_pseudo(doc, node, pc, st, states, shadow),
        };
        if !ok {
            return false;
        }
    }
    true
}

fn matches_pseudo<S: std::hash::BuildHasher>(
    doc: &Document,
    node: NodeId,
    pseudo: &PseudoClass,
    st: ElementState,
    states: &HashMap<NodeId, ElementState, S>,
    shadow: ShadowContext,
) -> bool {
    match pseudo {
        PseudoClass::Hover => st.hover,
        PseudoClass::Focus => st.focus,
        PseudoClass::Active => st.active,
        PseudoClass::FirstChild => prev_element_sibling(doc, node).is_none(),
        PseudoClass::LastChild => next_element_sibling(doc, node).is_none(),
        PseudoClass::Empty => {
            let mut cur = doc.node(node).first_child;
            while let Some(child) = cur {
                match &doc.node(child).data {
                    NodeData::Element(_) => return false,
                    NodeData::Text(t) if !t.is_empty() => return false,
                    _ => {}
                }
                cur = doc.node(child).next_sibling;
            }
            true
        }
        PseudoClass::OnlyChild => {
            prev_element_sibling(doc, node).is_none() && next_element_sibling(doc, node).is_none()
        }
        PseudoClass::Root => parent_element(doc, node).is_none(),
        PseudoClass::Link => {
            matches!(doc.tag_name(node), Some("a" | "area"))
                && doc.get_attribute(node, "href").is_some()
        }
        PseudoClass::Checked => is_checked(doc, node),
        PseudoClass::Disabled => is_form_control(doc, node) && is_disabled(doc, node),
        PseudoClass::Enabled => is_form_control(doc, node) && !is_disabled(doc, node),
        PseudoClass::FocusWithin => states.iter().any(|(&focused, state)| {
            state.focus
                && std::iter::successors(Some(focused), |&n| doc.node(n).parent).any(|n| n == node)
        }),
        PseudoClass::Never => false,
        PseudoClass::NthChild(formula) => {
            formula.matches(position(doc, node, prev_element_sibling, false))
        }
        PseudoClass::NthLastChild(formula) => {
            formula.matches(position(doc, node, next_element_sibling, false))
        }
        PseudoClass::NthOfType(formula) => {
            formula.matches(position(doc, node, prev_element_sibling, true))
        }
        PseudoClass::NthLastOfType(formula) => {
            formula.matches(position(doc, node, next_element_sibling, true))
        }
        PseudoClass::Not(list) => !list
            .iter()
            .any(|s| matches_selector(doc, node, s, AncestorBloom::empty(), states, shadow)),
        PseudoClass::Is(list) | PseudoClass::Where(list) => list
            .iter()
            .any(|s| matches_selector(doc, node, s, AncestorBloom::empty(), states, shadow)),
        PseudoClass::Host(inner) => {
            if !shadow.is_shadow_host {
                return false;
            }
            match inner {
                None => true,
                Some(sel) => {
                    matches_selector(doc, node, sel, AncestorBloom::empty(), states, shadow)
                }
            }
        }
    }
}

/// One-based position among siblings, counted in the direction of `step`.
fn position(
    doc: &Document,
    node: NodeId,
    step: fn(&Document, NodeId) -> Option<NodeId>,
    same_type: bool,
) -> i32 {
    let tag = doc.tag_name(node);
    let before = std::iter::successors(step(doc, node), |&n| step(doc, n))
        .filter(|&n| !same_type || doc.tag_name(n) == tag)
        .count();
    i32::try_from(before).map_or(i32::MAX, |n| n.saturating_add(1))
}

fn is_checked(doc: &Document, node: NodeId) -> bool {
    match doc.tag_name(node) {
        Some("input") => {
            let toggles = doc.get_attribute(node, "type").is_some_and(|kind| {
                kind.eq_ignore_ascii_case("checkbox") || kind.eq_ignore_ascii_case("radio")
            });
            toggles
                && doc
                    .form_states
                    .get(&node)
                    .and_then(|state| state.checked)
                    .unwrap_or_else(|| doc.get_attribute(node, "checked").is_some())
        }
        Some("option") => doc.get_attribute(node, "selected").is_some(),
        _ => false,
    }
}

fn is_form_control(doc: &Document, node: NodeId) -> bool {
    matches!(
        doc.tag_name(node),
        Some("button" | "input" | "select" | "textarea" | "option" | "optgroup" | "fieldset")
    )
}

fn is_disabled(doc: &Document, node: NodeId) -> bool {
    doc.get_attribute(node, "disabled").is_some()
        || std::iter::successors(parent_element(doc, node), |&n| parent_element(doc, n)).any(|n| {
            doc.tag_name(n) == Some("fieldset") && doc.get_attribute(n, "disabled").is_some()
        })
}

fn attr_matches(actual: &str, op: AttrOp, expected: &str, ci: bool) -> bool {
    let a = if ci {
        actual.to_ascii_lowercase()
    } else {
        actual.to_owned()
    };
    let b = if ci {
        expected.to_ascii_lowercase()
    } else {
        expected.to_owned()
    };
    match op {
        AttrOp::Exact => a == b,
        AttrOp::WhitespaceWord => !b.is_empty() && a.split_ascii_whitespace().any(|w| w == b),
        AttrOp::DashPrefix => a == b || a.starts_with(&format!("{b}-")),
        AttrOp::Prefix => !b.is_empty() && a.starts_with(&b),
        AttrOp::Suffix => !b.is_empty() && a.ends_with(&b),
        AttrOp::Substring => !b.is_empty() && a.contains(&b),
    }
}

fn parent_element(doc: &Document, node: NodeId) -> Option<NodeId> {
    let parent = doc.node(node).parent?;
    matches!(doc.node(parent).data, NodeData::Element(_)).then_some(parent)
}

fn prev_element_sibling(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut cur = doc.node(node).prev_sibling;
    while let Some(sib) = cur {
        if matches!(doc.node(sib).data, NodeData::Element(_)) {
            return Some(sib);
        }
        cur = doc.node(sib).prev_sibling;
    }
    None
}

fn next_element_sibling(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut cur = doc.node(node).next_sibling;
    while let Some(sib) = cur {
        if matches!(doc.node(sib).data, NodeData::Element(_)) {
            return Some(sib);
        }
        cur = doc.node(sib).next_sibling;
    }
    None
}

fn compute_ancestor_bloom_mask(
    first: &CompoundSelector,
    rest: &[(Combinator, CompoundSelector)],
) -> u64 {
    if rest.is_empty() {
        return 0;
    }
    // Every compound separated from the subject by an ancestor chain (` ` or `>`)
    // MUST appear in the subject's ancestor Bloom filter.
    let mut mask = 0_u64;
    let mut chain: Vec<&CompoundSelector> = Vec::with_capacity(rest.len() + 1);
    chain.push(first);
    for (_, c) in rest {
        chain.push(c);
    }

    let mut seen_ancestor_comb = false;
    for i in (0..rest.len()).rev() {
        match rest[i].0 {
            Combinator::Descendant | Combinator::Child => {
                seen_ancestor_comb = true;
            }
            Combinator::NextSibling | Combinator::SubsequentSibling => {}
        }
        if seen_ancestor_comb {
            // Only collect simple selectors that strictly belong to an ancestor (not sibling of ancestor)
            let is_direct_ancestor_compound =
                matches!(rest[i].0, Combinator::Descendant | Combinator::Child);
            if is_direct_ancestor_compound {
                for part in &chain[i].parts {
                    match part {
                        SimpleSelector::Tag(t) => mask |= hash_mask(b'T', t),
                        SimpleSelector::Id(id) => mask |= hash_mask(b'I', id),
                        SimpleSelector::Class(c) => mask |= hash_mask(b'C', c),
                        _ => {}
                    }
                }
            }
        }
    }
    mask
}

fn compute_selector_specificity(
    first: &CompoundSelector,
    rest: &[(Combinator, CompoundSelector)],
    pseudo_el: Option<&PseudoElement>,
) -> Specificity {
    let mut total = compute_compound_specificity(first);
    for (_, comp) in rest {
        total = total.add(compute_compound_specificity(comp));
    }
    if let Some(pe) = pseudo_el {
        total = total.add(match pe {
            PseudoElement::Before | PseudoElement::After => Specificity(0, 0, 1),
            PseudoElement::Slotted(inner) => Specificity(0, 0, 1).add(inner.specificity),
        });
    }
    total
}

fn compute_compound_specificity(comp: &CompoundSelector) -> Specificity {
    let mut spec = Specificity::default();
    for part in &comp.parts {
        let delta = match part {
            SimpleSelector::Universal => Specificity(0, 0, 0),
            SimpleSelector::Tag(_) => Specificity(0, 0, 1),
            SimpleSelector::Id(_) => Specificity(1, 0, 0),
            SimpleSelector::Class(_)
            | SimpleSelector::AttrExists(_)
            | SimpleSelector::AttrMatch { .. } => Specificity(0, 1, 0),
            SimpleSelector::Pseudo(pc) => match pc {
                PseudoClass::Where(_) => Specificity(0, 0, 0),
                PseudoClass::Not(list) | PseudoClass::Is(list) => {
                    list.iter().map(|s| s.specificity).max().unwrap_or_default()
                }
                PseudoClass::Host(Some(inner)) => Specificity(0, 1, 0).add(inner.specificity),
                _ => Specificity(0, 1, 0),
            },
        };
        spec = spec.add(delta);
    }
    spec
}

fn parse_compound(
    chars: &[char],
    pos: &mut usize,
    pseudo_el: &mut Option<PseudoElement>,
) -> Option<CompoundSelector> {
    let mut parts = Vec::new();
    while *pos < chars.len() {
        let ch = chars[*pos];
        if ch.is_ascii_whitespace() || matches!(ch, '>' | '+' | '~' | ',') {
            break;
        }
        match ch {
            '*' => {
                *pos += 1;
                parts.push(SimpleSelector::Universal);
            }
            '#' => {
                *pos += 1;
                let id = read_ident(chars, pos);
                if id.is_empty() {
                    return None;
                }
                parts.push(SimpleSelector::Id(id));
            }
            '.' => {
                *pos += 1;
                let cls = read_ident(chars, pos);
                if cls.is_empty() {
                    return None;
                }
                parts.push(SimpleSelector::Class(cls));
            }
            '[' => {
                parts.push(parse_attr_selector(chars, pos)?);
            }
            ':' => {
                *pos += 1;
                let double_colon = chars.get(*pos) == Some(&':');
                if double_colon {
                    *pos += 1;
                }
                let name = read_ident(chars, pos).to_ascii_lowercase();
                if name.is_empty() {
                    return None;
                }
                let arg = if chars.get(*pos) == Some(&'(') {
                    Some(read_paren_group(chars, pos)?)
                } else {
                    None
                };

                if double_colon || matches!(name.as_str(), "before" | "after") {
                    let pe = match name.as_str() {
                        "before" => PseudoElement::Before,
                        "after" => PseudoElement::After,
                        "slotted" => {
                            let inner = parse_selector(arg.as_deref()?.trim())?;
                            PseudoElement::Slotted(Box::new(inner))
                        }
                        _ => return None,
                    };
                    *pseudo_el = Some(pe);
                } else {
                    let pc = parse_pseudo_class(&name, arg.as_deref())?;
                    parts.push(SimpleSelector::Pseudo(pc));
                }
            }
            c if c.is_ascii_alphabetic() || c == '_' || c == '-' => {
                let tag = read_ident(chars, pos).to_ascii_lowercase();
                parts.push(SimpleSelector::Tag(tag));
            }
            _ => return None,
        }
    }
    if parts.is_empty() && pseudo_el.is_none() {
        return None;
    }
    Some(CompoundSelector { parts })
}

const FIRST: NthFormula = NthFormula { step: 0, offset: 1 };

fn parse_pseudo_class(name: &str, arg: Option<&str>) -> Option<PseudoClass> {
    match name {
        "hover" => Some(PseudoClass::Hover),
        "focus" | "focus-visible" => Some(PseudoClass::Focus),
        "focus-within" => Some(PseudoClass::FocusWithin),
        "root" => Some(PseudoClass::Root),
        "link" | "any-link" => Some(PseudoClass::Link),
        "checked" => Some(PseudoClass::Checked),
        "disabled" => Some(PseudoClass::Disabled),
        "enabled" => Some(PseudoClass::Enabled),
        "visited" | "target" | "indeterminate" | "fullscreen" | "modal" | "popover-open"
        | "autofill" => Some(PseudoClass::Never),
        "active" => Some(PseudoClass::Active),
        "first-child" => Some(PseudoClass::FirstChild),
        "last-child" => Some(PseudoClass::LastChild),
        "only-child" => Some(PseudoClass::OnlyChild),
        "first-of-type" => Some(PseudoClass::NthOfType(FIRST)),
        "last-of-type" => Some(PseudoClass::NthLastOfType(FIRST)),
        "empty" => Some(PseudoClass::Empty),
        "nth-child" => Some(PseudoClass::NthChild(parse_nth(arg?)?)),
        "nth-last-child" => Some(PseudoClass::NthLastChild(parse_nth(arg?)?)),
        "nth-of-type" => Some(PseudoClass::NthOfType(parse_nth(arg?)?)),
        "nth-last-of-type" => Some(PseudoClass::NthLastOfType(parse_nth(arg?)?)),
        "not" => {
            let list = parse_selector_list(arg?);
            (!list.is_empty()).then_some(PseudoClass::Not(list))
        }
        "is" => Some(PseudoClass::Is(parse_selector_list(arg?))),
        "where" => Some(PseudoClass::Where(parse_selector_list(arg?))),
        "host" => match arg {
            None => Some(PseudoClass::Host(None)),
            Some(a) => Some(PseudoClass::Host(Some(Box::new(parse_selector(a)?)))),
        },
        _ => None,
    }
}

fn parse_nth(raw: &str) -> Option<NthFormula> {
    let s: String = raw
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if s == "odd" {
        return Some(NthFormula { step: 2, offset: 1 });
    }
    if s == "even" {
        return Some(NthFormula { step: 2, offset: 0 });
    }
    if let Some(n_pos) = s.find('n') {
        let a_str = &s[..n_pos];
        let step = match a_str {
            "" | "+" => 1,
            "-" => -1,
            other => other.parse::<i32>().ok()?,
        };
        let b_str = &s[n_pos + 1..];
        let offset = if b_str.is_empty() {
            0
        } else {
            b_str.parse::<i32>().ok()?
        };
        Some(NthFormula { step, offset })
    } else {
        let offset = s.parse::<i32>().ok()?;
        Some(NthFormula { step: 0, offset })
    }
}

fn parse_attr_selector(chars: &[char], pos: &mut usize) -> Option<SimpleSelector> {
    *pos += 1; // skip '['
    let _ = skip_ws(chars, pos);
    let name = read_ident(chars, pos).to_ascii_lowercase();
    if name.is_empty() {
        return None;
    }
    let _ = skip_ws(chars, pos);
    if chars.get(*pos) == Some(&']') {
        *pos += 1;
        return Some(SimpleSelector::AttrExists(name));
    }

    let op = match (chars.get(*pos), chars.get(*pos + 1)) {
        (Some('='), _) => {
            *pos += 1;
            AttrOp::Exact
        }
        (Some('~'), Some('=')) => {
            *pos += 2;
            AttrOp::WhitespaceWord
        }
        (Some('|'), Some('=')) => {
            *pos += 2;
            AttrOp::DashPrefix
        }
        (Some('^'), Some('=')) => {
            *pos += 2;
            AttrOp::Prefix
        }
        (Some('$'), Some('=')) => {
            *pos += 2;
            AttrOp::Suffix
        }
        (Some('*'), Some('=')) => {
            *pos += 2;
            AttrOp::Substring
        }
        _ => return None,
    };

    let _ = skip_ws(chars, pos);
    let value = if let Some(&q @ ('"' | '\'')) = chars.get(*pos) {
        *pos += 1;
        let mut val = String::new();
        while *pos < chars.len() {
            let ch = chars[*pos];
            *pos += 1;
            if ch == q {
                break;
            }
            if ch == '\\' && *pos < chars.len() {
                val.push(chars[*pos]);
                *pos += 1;
            } else {
                val.push(ch);
            }
        }
        val
    } else {
        let mut val = String::new();
        while *pos < chars.len() && !chars[*pos].is_ascii_whitespace() && chars[*pos] != ']' {
            val.push(chars[*pos]);
            *pos += 1;
        }
        val
    };

    let _ = skip_ws(chars, pos);
    let mut case_insensitive = false;
    if matches!(chars.get(*pos), Some('i' | 'I')) {
        case_insensitive = true;
        *pos += 1;
        let _ = skip_ws(chars, pos);
    } else if matches!(chars.get(*pos), Some('s' | 'S')) {
        *pos += 1;
        let _ = skip_ws(chars, pos);
    }

    if chars.get(*pos) != Some(&']') {
        return None;
    }
    *pos += 1;
    Some(SimpleSelector::AttrMatch {
        name,
        op,
        value,
        case_insensitive,
    })
}

fn read_paren_group(chars: &[char], pos: &mut usize) -> Option<String> {
    if chars.get(*pos) != Some(&'(') {
        return None;
    }
    *pos += 1;
    let mut depth = 1_u32;
    let mut out = String::new();
    while *pos < chars.len() && depth > 0 {
        let ch = chars[*pos];
        *pos += 1;
        match ch {
            '(' => {
                depth += 1;
                out.push(ch);
            }
            ')' => {
                depth -= 1;
                if depth > 0 {
                    out.push(ch);
                }
            }
            _ => out.push(ch),
        }
    }
    (depth == 0).then_some(out)
}

fn read_ident(chars: &[char], pos: &mut usize) -> String {
    let mut out = String::new();
    while *pos < chars.len()
        && (chars[*pos].is_ascii_alphanumeric() || chars[*pos] == '-' || chars[*pos] == '_')
    {
        out.push(chars[*pos]);
        *pos += 1;
    }
    out
}

fn skip_ws(chars: &[char], pos: &mut usize) -> bool {
    let start = *pos;
    while *pos < chars.len() && chars[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
    *pos > start
}
