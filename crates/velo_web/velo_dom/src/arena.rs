//! Cycle-free Arena DOM (`Document` + `Vec<NodeRecord>` + `NodeId(u32)`).
//!
//! Zero `Rc<RefCell<T>>` reference cycles: every node lives in a flat contiguous `Vec`,
//! linked by lightweight `Option<NodeId>` handles.

use crate::atom::{Atom, AtomInterner};
use crate::editing::FormControlState;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::Write as _;

/// Strongly-typed 32-bit arena index into `Document::nodes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NodeId(pub u32);

/// XML/HTML namespace per WHATWG DOM Living Standard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Namespace {
    #[default]
    Html,
    Svg,
    MathMl,
}

/// Document quirks mode determined by DOCTYPE per WHATWG §13.2.6.4.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum QuirksMode {
    #[default]
    NoQuirks,
    LimitedQuirks,
    Quirks,
}

/// Interned element attribute `(name_atom, value)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribute {
    pub name: Atom,
    pub value: String,
}

/// Element payload inside an arena node.
#[derive(Debug, Clone)]
pub struct ElementData {
    pub tag: Atom,
    pub namespace: Namespace,
    pub attributes: Vec<Attribute>,
    /// For `<template>`, points to its inert `DocumentFragment` node.
    pub template_contents: Option<NodeId>,
}

/// Shadow DOM encapsulation mode (`open` exposes `el.shadowRoot`, `closed` hides it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ShadowRootMode {
    Open,
    Closed,
}

/// Payload of a `NodeData::ShadowRoot` node attached to a host element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShadowRootData {
    pub mode: ShadowRootMode,
    pub host: NodeId,
}

/// Discriminated payload of a DOM node.
#[derive(Debug, Clone)]
pub enum NodeData {
    Document,
    DocumentFragment,
    ShadowRoot(ShadowRootData),
    DocumentType {
        name: String,
        public_id: String,
        system_id: String,
    },
    Element(ElementData),
    Text(String),
    Comment(String),
}

/// Contiguous node record inside `Document::nodes`.
#[derive(Debug, Clone)]
pub struct NodeRecord {
    pub id: NodeId,
    pub parent: Option<NodeId>,
    pub first_child: Option<NodeId>,
    pub last_child: Option<NodeId>,
    pub prev_sibling: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
    pub shadow_root: Option<NodeId>,
    pub data: NodeData,
}

/// Root arena owning all DOM nodes and the `AtomInterner`.
#[derive(Debug, Clone)]
pub struct Document {
    pub atoms: AtomInterner,
    pub nodes: Vec<NodeRecord>,
    pub root: NodeId,
    pub quirks_mode: QuirksMode,
    pub form_states: HashMap<NodeId, FormControlState>,
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

impl Document {
    #[must_use]
    pub fn new() -> Self {
        let root = NodeId(0);
        let root_node = NodeRecord {
            id: root,
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
            shadow_root: None,
            data: NodeData::Document,
        };
        Self {
            atoms: AtomInterner::new(),
            nodes: vec![root_node],
            root,
            quirks_mode: QuirksMode::NoQuirks,
            form_states: HashMap::new(),
        }
    }

    /// Allocates a detached node in the arena and returns its `NodeId`.
    pub fn alloc_node(&mut self, data: NodeData) -> NodeId {
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(NodeRecord {
            id,
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
            shadow_root: None,
            data,
        });
        id
    }

    pub fn create_element(
        &mut self,
        tag_name: &str,
        namespace: Namespace,
        raw_attrs: &[(String, String)],
    ) -> NodeId {
        let tag = self.atoms.intern(tag_name);
        let mut attributes = Vec::with_capacity(raw_attrs.len());
        for (k, v) in raw_attrs {
            let name = self.atoms.intern(k);
            if !attributes.iter().any(|a: &Attribute| a.name == name) {
                attributes.push(Attribute {
                    name,
                    value: v.clone(),
                });
            }
        }
        let template_contents = if namespace == Namespace::Html && tag_name == "template" {
            Some(self.alloc_node(NodeData::DocumentFragment))
        } else {
            None
        };
        self.alloc_node(NodeData::Element(ElementData {
            tag,
            namespace,
            attributes,
            template_contents,
        }))
    }

    pub fn create_text(&mut self, text: impl Into<String>) -> NodeId {
        self.alloc_node(NodeData::Text(text.into()))
    }

    pub fn create_comment(&mut self, text: impl Into<String>) -> NodeId {
        self.alloc_node(NodeData::Comment(text.into()))
    }

    pub fn create_doctype(&mut self, name: String, public_id: String, system_id: String) -> NodeId {
        self.alloc_node(NodeData::DocumentType {
            name,
            public_id,
            system_id,
        })
    }

    pub fn create_fragment(&mut self) -> NodeId {
        self.alloc_node(NodeData::DocumentFragment)
    }

    #[must_use]
    pub fn node(&self, id: NodeId) -> &NodeRecord {
        &self.nodes[id.0 as usize]
    }

    pub fn node_mut(&mut self, id: NodeId) -> &mut NodeRecord {
        &mut self.nodes[id.0 as usize]
    }

    /// Detaches `child` from its current parent (if any).
    pub fn detach(&mut self, child: NodeId) {
        let (parent, prev, next) = {
            let rec = self.node(child);
            (rec.parent, rec.prev_sibling, rec.next_sibling)
        };
        let Some(parent_id) = parent else {
            return;
        };

        if let Some(p) = prev {
            self.node_mut(p).next_sibling = next;
        } else {
            self.node_mut(parent_id).first_child = next;
        }
        if let Some(n) = next {
            self.node_mut(n).prev_sibling = prev;
        } else {
            self.node_mut(parent_id).last_child = prev;
        }
        let c = self.node_mut(child);
        c.parent = None;
        c.prev_sibling = None;
        c.next_sibling = None;
    }

    /// Appends `child` as the last child of `parent` (detaching from any prior parent first).
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        self.detach(child);
        let old_last = self.node(parent).last_child;
        if let Some(last) = old_last {
            self.node_mut(last).next_sibling = Some(child);
        } else {
            self.node_mut(parent).first_child = Some(child);
        }
        self.node_mut(parent).last_child = Some(child);
        let c = self.node_mut(child);
        c.parent = Some(parent);
        c.prev_sibling = old_last;
        c.next_sibling = None;
    }

    /// Inserts `child` immediately before `reference` inside `parent`.
    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, reference: NodeId) {
        self.detach(child);
        let prev = self.node(reference).prev_sibling;
        if let Some(p) = prev {
            self.node_mut(p).next_sibling = Some(child);
        } else {
            self.node_mut(parent).first_child = Some(child);
        }
        self.node_mut(reference).prev_sibling = Some(child);
        let c = self.node_mut(child);
        c.parent = Some(parent);
        c.prev_sibling = prev;
        c.next_sibling = Some(reference);
    }

    /// Appends text to `parent`, coalescing into the last child if it is already a `Text` node.
    pub fn append_text(&mut self, parent: NodeId, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(last) = self.node(parent).last_child
            && let NodeData::Text(existing) = &mut self.node_mut(last).data
        {
            existing.push_str(text);
            return;
        }
        let node = self.create_text(text);
        self.append_child(parent, node);
    }

    /// Inserts text immediately before `reference` inside `parent`, coalescing with previous `Text` sibling.
    pub fn insert_text_before(&mut self, parent: NodeId, text: &str, reference: NodeId) {
        if text.is_empty() {
            return;
        }
        if let Some(prev) = self.node(reference).prev_sibling
            && let NodeData::Text(existing) = &mut self.node_mut(prev).data
        {
            existing.push_str(text);
            return;
        }
        let node = self.create_text(text);
        self.insert_before(parent, node, reference);
    }

    /// Moves all children of `from` to the end of `to`.
    pub fn reparent_children(&mut self, from: NodeId, to: NodeId) {
        while let Some(child) = self.node(from).first_child {
            self.append_child(to, child);
        }
    }

    /// Iterates direct child `NodeId`s of `parent` in tree order.
    #[must_use]
    pub fn children(&self, parent: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut cur = self.node(parent).first_child;
        while let Some(id) = cur {
            out.push(id);
            cur = self.node(id).next_sibling;
        }
        out
    }

    /// Returns the element tag name if `id` is an `Element`.
    #[must_use]
    pub fn tag_name(&self, id: NodeId) -> Option<&str> {
        match &self.node(id).data {
            NodeData::Element(el) => Some(self.atoms.resolve(el.tag)),
            _ => None,
        }
    }

    /// Returns the element namespace if `id` is an `Element`.
    #[must_use]
    pub fn namespace(&self, id: NodeId) -> Option<Namespace> {
        match &self.node(id).data {
            NodeData::Element(el) => Some(el.namespace),
            _ => None,
        }
    }

    /// Reads an element attribute value by name.
    #[must_use]
    pub fn get_attribute(&self, id: NodeId, name: &str) -> Option<&str> {
        let atom = self.atoms.get(name)?;
        match &self.node(id).data {
            NodeData::Element(el) => el
                .attributes
                .iter()
                .find(|a| a.name == atom)
                .map(|a| a.value.as_str()),
            _ => None,
        }
    }

    /// Sets or appends an attribute on an element node.
    pub fn set_attribute(&mut self, id: NodeId, name: &str, value: String) {
        let atom = self.atoms.intern(name);
        if let NodeData::Element(el) = &mut self.node_mut(id).data {
            if let Some(existing) = el.attributes.iter_mut().find(|a| a.name == atom) {
                existing.value = value;
            } else {
                el.attributes.push(Attribute { name: atom, value });
            }
        }
    }

    /// Merges missing attributes from `attrs` onto `id` (used for HTML5 `<html>`/`<body>` merge).
    pub fn merge_missing_attributes(&mut self, id: NodeId, attrs: &[(String, String)]) {
        for (k, v) in attrs {
            let atom = self.atoms.intern(k);
            if let NodeData::Element(el) = &mut self.node_mut(id).data
                && !el.attributes.iter().any(|a| a.name == atom)
            {
                el.attributes.push(Attribute {
                    name: atom,
                    value: v.clone(),
                });
            }
        }
    }

    /// Returns the concatenated descendant text content of `id`.
    #[must_use]
    pub fn text_content(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.collect_text(id, &mut out);
        out
    }

    fn collect_text(&self, id: NodeId, out: &mut String) {
        match &self.node(id).data {
            NodeData::Text(t) => out.push_str(t),
            NodeData::Element(_)
            | NodeData::Document
            | NodeData::DocumentFragment
            | NodeData::ShadowRoot(_) => {
                let mut cur = self.node(id).first_child;
                while let Some(child) = cur {
                    self.collect_text(child, out);
                    cur = self.node(child).next_sibling;
                }
            }
            NodeData::Comment(_) | NodeData::DocumentType { .. } => {}
        }
    }

    /// Finds the first descendant element matching `tag` in tree order.
    #[must_use]
    pub fn find_first_tag(&self, root: NodeId, tag: &str) -> Option<NodeId> {
        if self.tag_name(root) == Some(tag) {
            return Some(root);
        }
        let mut cur = self.node(root).first_child;
        while let Some(child) = cur {
            if let Some(found) = self.find_first_tag(child, tag) {
                return Some(found);
            }
            cur = self.node(child).next_sibling;
        }
        None
    }

    /// Collects all descendant elements matching `tag` in tree order.
    #[must_use]
    pub fn find_all_tags(&self, root: NodeId, tag: &str) -> Vec<NodeId> {
        let mut out = Vec::new();
        self.collect_tags(root, tag, &mut out);
        out
    }

    fn collect_tags(&self, id: NodeId, tag: &str, out: &mut Vec<NodeId>) {
        if self.tag_name(id) == Some(tag) {
            out.push(id);
        }
        let mut cur = self.node(id).first_child;
        while let Some(child) = cur {
            self.collect_tags(child, tag, out);
            cur = self.node(child).next_sibling;
        }
    }

    /// Serializes children of `id` into HTML (`innerHTML`).
    #[must_use]
    pub fn inner_html(&self, id: NodeId) -> String {
        let mut out = String::new();
        let mut cur = self.node(id).first_child;
        while let Some(child) = cur {
            self.serialize_node(child, &mut out);
            cur = self.node(child).next_sibling;
        }
        out
    }

    /// Serializes `id` itself and its descendants into HTML (`outerHTML`).
    #[must_use]
    pub fn outer_html(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.serialize_node(id, &mut out);
        out
    }

    fn serialize_node(&self, id: NodeId, out: &mut String) {
        match &self.node(id).data {
            NodeData::Document | NodeData::DocumentFragment | NodeData::ShadowRoot(_) => {
                let mut cur = self.node(id).first_child;
                while let Some(child) = cur {
                    self.serialize_node(child, out);
                    cur = self.node(child).next_sibling;
                }
            }
            NodeData::DocumentType { name, .. } => {
                let _ = write!(out, "<!DOCTYPE {name}>");
            }
            NodeData::Comment(c) => {
                let _ = write!(out, "<!--{c}-->");
            }
            NodeData::Text(t) => {
                for ch in t.chars() {
                    match ch {
                        '&' => out.push_str("&amp;"),
                        '<' => out.push_str("&lt;"),
                        '>' => out.push_str("&gt;"),
                        _ => out.push(ch),
                    }
                }
            }
            NodeData::Element(el) => {
                let tag = self.atoms.resolve(el.tag);
                out.push('<');
                out.push_str(tag);
                for attr in &el.attributes {
                    let name = self.atoms.resolve(attr.name);
                    out.push(' ');
                    out.push_str(name);
                    out.push_str("=\"");
                    for ch in attr.value.chars() {
                        match ch {
                            '&' => out.push_str("&amp;"),
                            '"' => out.push_str("&quot;"),
                            _ => out.push(ch),
                        }
                    }
                    out.push('"');
                }
                out.push('>');
                if el.namespace == Namespace::Html && is_void_element(tag) {
                    return;
                }
                if let Some(tpl) = el.template_contents {
                    self.serialize_node(tpl, out);
                } else {
                    let mut cur = self.node(id).first_child;
                    while let Some(child) = cur {
                        self.serialize_node(child, out);
                        cur = self.node(child).next_sibling;
                    }
                }
                let _ = write!(out, "</{tag}>");
            }
        }
    }
}

/// Returns `true` for HTML5 void elements that have no closing tag.
#[must_use]
pub fn is_void_element(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}
