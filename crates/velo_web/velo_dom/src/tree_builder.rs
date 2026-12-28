//! Compact original HTML tree builder for `velo-dom`.
//!
//! Converts tokens from `Tokenizer` into a cycle-free arena `Document`, handling
//! implicit document structure (`html`/`head`/`body`), void elements, implied closures,
//! foster placement for misplaced table content, basic formatting re-opening,
//! `<template>` inert fragments, SVG/MathML namespaces, and fragment parsing.

use crate::arena::{
    Document, Namespace, NodeData, NodeId, QuirksMode, ShadowRootMode, is_void_element,
};
use crate::tokenizer::{Token, Tokenizer, TokenizerState};

/// Metadata captured when a `<script>` element completes during parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptDescriptor {
    pub node_id: NodeId,
    pub src: Option<String>,
    pub is_async: bool,
    pub is_defer: bool,
    pub is_module: bool,
    pub inline_source: String,
}

/// Output of parsing a full HTML document.
#[derive(Debug, Clone)]
pub struct ParseOutput {
    pub document: Document,
    pub scripts: Vec<ScriptDescriptor>,
}

/// Parses a full HTML document string into an arena `Document`.
#[must_use]
pub fn parse_html(input: &str) -> ParseOutput {
    let mut builder = DomBuilder::new(Document::new(), false);
    builder.run(input, None);
    ParseOutput {
        document: builder.doc,
        scripts: builder.scripts,
    }
}

/// Parses an HTML fragment in the context of `context_tag` (e.g. `"div"`, `"tbody"`, `"svg"`).
#[must_use]
pub fn parse_fragment(context_tag: &str, input: &str) -> (Document, NodeId) {
    let mut doc = Document::new();
    let frag = doc.create_fragment();
    let ctx_lower = context_tag.to_ascii_lowercase();
    let mut builder = DomBuilder::new(doc, true);
    builder.stack.push(frag);
    if ctx_lower == "svg" {
        builder.default_ns = Namespace::Svg;
    } else if ctx_lower == "math" {
        builder.default_ns = Namespace::MathMl;
    }
    builder.run(input, Some(&ctx_lower));
    (builder.doc, frag)
}

#[derive(Debug, Clone)]
struct FormatMark {
    node_id: NodeId,
    tag: String,
    attrs: Vec<(String, String)>,
}

struct DomBuilder {
    doc: Document,
    stack: Vec<NodeId>,
    formats: Vec<FormatMark>,
    scripts: Vec<ScriptDescriptor>,
    html_node: Option<NodeId>,
    head_node: Option<NodeId>,
    body_node: Option<NodeId>,
    saw_doctype: bool,
    fragment_mode: bool,
    default_ns: Namespace,
}

impl DomBuilder {
    fn new(doc: Document, fragment_mode: bool) -> Self {
        Self {
            doc,
            stack: Vec::new(),
            formats: Vec::new(),
            scripts: Vec::new(),
            html_node: None,
            head_node: None,
            body_node: None,
            saw_doctype: false,
            fragment_mode,
            default_ns: Namespace::Html,
        }
    }

    fn run(&mut self, input: &str, context_tag: Option<&str>) {
        let mut tok = Tokenizer::new(input);
        if let Some(ctx) = context_tag {
            match ctx {
                "title" | "textarea" => {
                    tok.set_last_start_tag(ctx);
                    tok.set_state(TokenizerState::Rcdata);
                }
                "style" | "xmp" | "iframe" | "noembed" | "noframes" => {
                    tok.set_last_start_tag(ctx);
                    tok.set_state(TokenizerState::Rawtext);
                }
                "script" => {
                    tok.set_last_start_tag("script");
                    tok.set_state(TokenizerState::ScriptData);
                }
                "plaintext" => tok.set_state(TokenizerState::Plaintext),
                _ => {}
            }
        }

        loop {
            let ns = self.current_namespace();
            tok.set_allow_cdata(ns != Namespace::Html);
            let token = tok.next_token();
            match token {
                Token::Eof => break,
                Token::Doctype {
                    name,
                    public_id,
                    system_id,
                    force_quirks,
                } => self.on_doctype(name, public_id, system_id, force_quirks),
                Token::Comment(data) => self.on_comment(data),
                Token::Text(text) => self.on_text(&text),
                Token::StartTag {
                    name,
                    attributes,
                    self_closing,
                } => self.on_start_tag(&mut tok, &name, &attributes, self_closing),
                Token::EndTag { name } => self.on_end_tag(&name),
            }
        }

        if !self.fragment_mode {
            self.ensure_body();
        }
    }

    fn current_node(&self) -> NodeId {
        self.stack.last().copied().unwrap_or(self.doc.root)
    }

    fn current_namespace(&self) -> Namespace {
        for &id in self.stack.iter().rev() {
            if let Some(ns) = self.doc.namespace(id) {
                return ns;
            }
        }
        self.default_ns
    }

    fn in_template(&self) -> bool {
        self.stack
            .iter()
            .rev()
            .any(|&id| self.doc.tag_name(id) == Some("template"))
    }

    fn insertion_target(&self) -> NodeId {
        let cur = self.current_node();
        if let crate::arena::NodeData::Element(el) = &self.doc.node(cur).data
            && let Some(tpl) = el.template_contents
        {
            return tpl;
        }
        cur
    }

    fn ensure_html(&mut self) -> NodeId {
        if let Some(id) = self.html_node {
            return id;
        }
        self.assume_quirks_without_doctype();
        let id = self.doc.create_element("html", Namespace::Html, &[]);
        self.doc.append_child(self.doc.root, id);
        self.stack.push(id);
        self.html_node = Some(id);
        id
    }

    /// Content before any doctype puts the document in quirks mode.
    fn assume_quirks_without_doctype(&mut self) {
        if !self.fragment_mode && !self.saw_doctype {
            self.doc.quirks_mode = QuirksMode::Quirks;
        }
    }

    fn ensure_head(&mut self) -> NodeId {
        if let Some(id) = self.head_node {
            return id;
        }
        let html = self.ensure_html();
        let id = self.doc.create_element("head", Namespace::Html, &[]);
        self.doc.append_child(html, id);
        self.head_node = Some(id);
        id
    }

    fn ensure_body(&mut self) -> NodeId {
        if self.fragment_mode {
            return self.current_node();
        }
        if let Some(id) = self.body_node {
            return id;
        }
        let html = self.ensure_html();
        let _ = self.ensure_head();
        // Pop head if still open on stack
        if self.stack.last() == self.head_node.as_ref() {
            let _ = self.stack.pop();
        }
        let id = self.doc.create_element("body", Namespace::Html, &[]);
        self.doc.append_child(html, id);
        self.stack.push(id);
        self.body_node = Some(id);
        id
    }

    fn on_doctype(
        &mut self,
        name: Option<String>,
        public_id: Option<String>,
        system_id: Option<String>,
        force_quirks: bool,
    ) {
        if self.fragment_mode || self.html_node.is_some() {
            return;
        }
        self.saw_doctype = true;
        let name_str = name.unwrap_or_default();
        let pub_str = public_id.unwrap_or_default();
        let sys_str = system_id.unwrap_or_default();
        self.doc.quirks_mode = if force_quirks || name_str != "html" {
            QuirksMode::Quirks
        } else if !pub_str.is_empty() || !sys_str.is_empty() {
            QuirksMode::LimitedQuirks
        } else {
            QuirksMode::NoQuirks
        };
        let dt = self.doc.create_doctype(name_str, pub_str, sys_str);
        self.doc.append_child(self.doc.root, dt);
    }

    fn on_comment(&mut self, data: String) {
        let target = self.insertion_target();
        let node = self.doc.create_comment(data);
        self.doc.append_child(target, node);
    }

    fn on_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if !self.fragment_mode && self.body_node.is_none() && !self.in_template() {
            let in_head_child = self
                .stack
                .last()
                .and_then(|&id| self.doc.tag_name(id))
                .is_some_and(|t| {
                    matches!(t, "title" | "style" | "script" | "noscript" | "template")
                });
            if !in_head_child {
                if text.chars().all(|c| c.is_ascii_whitespace()) {
                    return;
                }
                let _ = self.ensure_body();
            }
        }

        if let Some((parent, table_id)) = self.foster_anchor()
            && !text.chars().all(|c| c.is_ascii_whitespace())
        {
            self.doc.insert_text_before(parent, text, table_id);
            return;
        }

        let target = self.insertion_target();
        self.doc.append_text(target, text);
    }

    fn foster_anchor(&self) -> Option<(NodeId, NodeId)> {
        let cur = self.current_node();
        let tag = self.doc.tag_name(cur)?;
        if !matches!(tag, "table" | "tbody" | "thead" | "tfoot" | "tr") {
            return None;
        }
        let table_id = self
            .stack
            .iter()
            .rev()
            .copied()
            .find(|&id| self.doc.tag_name(id) == Some("table"))?;
        let parent = self.doc.node(table_id).parent?;
        Some((parent, table_id))
    }

    fn on_start_tag(
        &mut self,
        tok: &mut Tokenizer,
        raw_name: &str,
        raw_attrs: &[(String, String)],
        self_closing: bool,
    ) {
        if !self.fragment_mode {
            match raw_name {
                "html" => {
                    if let Some(id) = self.html_node {
                        self.doc.merge_missing_attributes(id, raw_attrs);
                    } else {
                        self.assume_quirks_without_doctype();
                        let id = self.doc.create_element("html", Namespace::Html, raw_attrs);
                        self.doc.append_child(self.doc.root, id);
                        self.stack.push(id);
                        self.html_node = Some(id);
                    }
                    return;
                }
                "head" => {
                    if self.head_node.is_none() {
                        let html = self.ensure_html();
                        let id = self.doc.create_element("head", Namespace::Html, raw_attrs);
                        self.doc.append_child(html, id);
                        self.stack.push(id);
                        self.head_node = Some(id);
                    }
                    return;
                }
                "body" => {
                    if let Some(id) = self.body_node {
                        self.doc.merge_missing_attributes(id, raw_attrs);
                    } else {
                        let html = self.ensure_html();
                        let _ = self.ensure_head();
                        if self.stack.last() == self.head_node.as_ref() {
                            let _ = self.stack.pop();
                        }
                        let id = self.doc.create_element("body", Namespace::Html, raw_attrs);
                        self.doc.append_child(html, id);
                        self.stack.push(id);
                        self.body_node = Some(id);
                    }
                    return;
                }
                _ => {}
            }

            if self.body_node.is_none() && !self.in_template() {
                if is_head_element(raw_name) {
                    let head = self.ensure_head();
                    if self.stack.last() != Some(&head) {
                        self.stack.push(head);
                    }
                } else {
                    let _ = self.ensure_body();
                }
            }
        }

        // Determine namespace (HTML vs SVG vs MathML)
        let mut ns = self.current_namespace();
        if raw_name == "svg" {
            ns = Namespace::Svg;
        } else if raw_name == "math" {
            ns = Namespace::MathMl;
        } else if ns != Namespace::Html && self.is_html_integration_point() {
            ns = Namespace::Html;
        }

        // Apply implied closures and table auto-scaffolding in HTML namespace
        if ns == Namespace::Html {
            self.apply_html_start_rules(raw_name);
        }

        let tag_name = adjust_tag_name(raw_name, ns);
        let attrs = adjust_attributes(raw_attrs, ns);

        let node_id = self.doc.create_element(&tag_name, ns, &attrs);
        if ns == Namespace::Html
            && !is_table_internal(raw_name)
            && let Some((parent, table_id)) = self.foster_anchor()
        {
            self.doc.insert_before(parent, node_id, table_id);
        } else {
            let target = self.insertion_target();
            self.doc.append_child(target, node_id);
        }

        let void_or_foreign_self_close = (ns == Namespace::Html && is_void_element(&tag_name))
            || (ns != Namespace::Html && self_closing);

        if !void_or_foreign_self_close {
            self.stack.push(node_id);
            if ns == Namespace::Html && is_formatting_tag(&tag_name) {
                self.formats.push(FormatMark {
                    node_id,
                    tag: tag_name.clone(),
                    attrs,
                });
            }
            if ns == Namespace::Html {
                match tag_name.as_str() {
                    "title" | "textarea" => tok.set_state(TokenizerState::Rcdata),
                    "style" | "xmp" | "iframe" | "noembed" | "noframes" => {
                        tok.set_state(TokenizerState::Rawtext);
                    }
                    "script" => tok.set_state(TokenizerState::ScriptData),
                    "plaintext" => tok.set_state(TokenizerState::Plaintext),
                    _ => {}
                }
            }
        }
    }

    fn on_end_tag(&mut self, raw_name: &str) {
        if raw_name == "p" && !self.has_in_scope("p") {
            let target = self.insertion_target();
            let empty_p = self.doc.create_element("p", Namespace::Html, &[]);
            self.doc.append_child(target, empty_p);
            return;
        }

        // Handle misnested formatting tags (e.g. `<b><i>1</b>2</i>`)
        if is_formatting_tag(raw_name) && self.close_formatting_tag(raw_name) {
            return;
        }

        let Some(idx) = self.stack.iter().rposition(|&id| {
            self.doc
                .tag_name(id)
                .is_some_and(|t| t.eq_ignore_ascii_case(raw_name))
        }) else {
            return;
        };

        // Do not pop below fragment root or document html/body boundaries unexpectedly
        if self.fragment_mode && idx == 0 {
            return;
        }

        let popped = self.stack.split_off(idx);
        for id in popped {
            if self.doc.tag_name(id) == Some("script") {
                self.record_script(id);
            } else if self.doc.tag_name(id) == Some("template") {
                self.maybe_attach_declarative_shadow_root(id);
            }
            self.formats.retain(|f| f.node_id != id);
        }
    }

    /// Declarative Shadow DOM: `<template shadowrootmode="open|closed">` attaches its
    /// fragment content as a `ShadowRoot` on its parent element and removes the `<template>`.
    fn maybe_attach_declarative_shadow_root(&mut self, tpl_id: NodeId) {
        let Some(mode_attr) = self.doc.get_attribute(tpl_id, "shadowrootmode") else {
            return;
        };
        let mode = if mode_attr.eq_ignore_ascii_case("open") {
            ShadowRootMode::Open
        } else if mode_attr.eq_ignore_ascii_case("closed") {
            ShadowRootMode::Closed
        } else {
            return;
        };
        let Some(host) = self.doc.node(tpl_id).parent else {
            return;
        };
        let frag = match &self.doc.node(tpl_id).data {
            NodeData::Element(el) => el.template_contents,
            _ => None,
        };
        let Some(frag_id) = frag else {
            return;
        };
        if let Ok(sr_id) = self.doc.attach_shadow(host, mode) {
            self.doc.reparent_children(frag_id, sr_id);
            self.doc.detach(tpl_id);
        }
    }

    /// Re-opens active inner formatting tags when an outer formatting tag closes early.
    fn close_formatting_tag(&mut self, tag: &str) -> bool {
        let Some(fmt_pos) = self.formats.iter().rposition(|f| f.tag == tag) else {
            return false;
        };
        let target_node = self.formats[fmt_pos].node_id;
        let Some(stack_pos) = self.stack.iter().rposition(|&id| id == target_node) else {
            self.formats.remove(fmt_pos);
            return true;
        };

        if stack_pos + 1 == self.stack.len() {
            let _ = self.stack.pop();
            self.formats.remove(fmt_pos);
            return true;
        }

        // Collect inner formatting elements above `stack_pos` so they re-open cleanly
        let reopened: Vec<(String, Vec<(String, String)>)> = self.stack[stack_pos + 1..]
            .iter()
            .filter_map(|&id| {
                self.formats
                    .iter()
                    .find(|f| f.node_id == id)
                    .map(|f| (f.tag.clone(), f.attrs.clone()))
            })
            .collect();

        if reopened.is_empty() {
            return false;
        }

        let popped = self.stack.split_off(stack_pos);
        for id in popped {
            self.formats.retain(|f| f.node_id != id);
        }

        for (rtag, rattrs) in reopened {
            let new_id = self.doc.create_element(&rtag, Namespace::Html, &rattrs);
            let parent = self.insertion_target();
            self.doc.append_child(parent, new_id);
            self.stack.push(new_id);
            self.formats.push(FormatMark {
                node_id: new_id,
                tag: rtag,
                attrs: rattrs,
            });
        }
        true
    }

    fn apply_html_start_rules(&mut self, tag: &str) {
        if closes_paragraph(tag) {
            self.close_if_open("p");
        }
        match tag {
            "li" => self.close_if_open("li"),
            "dt" | "dd" => {
                self.close_if_open("dt");
                self.close_if_open("dd");
            }
            "option" => self.close_if_open("option"),
            "optgroup" => {
                self.close_if_open("option");
                self.close_if_open("optgroup");
            }
            "tr" => {
                self.close_if_open("td");
                self.close_if_open("th");
                self.close_if_open("tr");
                if self.doc.tag_name(self.current_node()) == Some("table") {
                    let tbody = self.doc.create_element("tbody", Namespace::Html, &[]);
                    let table = self.current_node();
                    self.doc.append_child(table, tbody);
                    self.stack.push(tbody);
                }
            }
            "td" | "th" => {
                self.close_if_open("td");
                self.close_if_open("th");
                if self.doc.tag_name(self.current_node()) == Some("table") {
                    let tbody = self.doc.create_element("tbody", Namespace::Html, &[]);
                    let table = self.current_node();
                    self.doc.append_child(table, tbody);
                    self.stack.push(tbody);
                }
                if matches!(
                    self.doc.tag_name(self.current_node()),
                    Some("tbody" | "thead" | "tfoot")
                ) {
                    let tr = self.doc.create_element("tr", Namespace::Html, &[]);
                    let section = self.current_node();
                    self.doc.append_child(section, tr);
                    self.stack.push(tr);
                }
            }
            "tbody" | "thead" | "tfoot" => {
                self.close_if_open("td");
                self.close_if_open("th");
                self.close_if_open("tr");
                self.close_if_open("tbody");
                self.close_if_open("thead");
                self.close_if_open("tfoot");
            }
            _ => {}
        }
    }

    fn has_in_scope(&self, tag: &str) -> bool {
        for &id in self.stack.iter().rev() {
            if let Some(t) = self.doc.tag_name(id) {
                if t == tag {
                    return true;
                }
                if matches!(t, "html" | "table" | "template" | "foreignObject") {
                    return false;
                }
            }
        }
        false
    }

    fn close_if_open(&mut self, tag: &str) {
        if !self.has_in_scope(tag) {
            return;
        }
        if let Some(idx) = self
            .stack
            .iter()
            .rposition(|&id| self.doc.tag_name(id) == Some(tag))
        {
            let popped = self.stack.split_off(idx);
            for id in popped {
                self.formats.retain(|f| f.node_id != id);
            }
        }
    }

    fn is_html_integration_point(&self) -> bool {
        let cur = self.current_node();
        matches!(
            (self.doc.namespace(cur), self.doc.tag_name(cur)),
            (
                Some(Namespace::Svg),
                Some("foreignObject" | "desc" | "title")
            ) | (Some(Namespace::MathMl), Some("annotation-xml"))
        )
    }

    fn record_script(&mut self, id: NodeId) {
        let src = self.doc.get_attribute(id, "src").map(str::to_owned);
        let is_async = self.doc.get_attribute(id, "async").is_some();
        let is_defer = self.doc.get_attribute(id, "defer").is_some();
        let is_module = self
            .doc
            .get_attribute(id, "type")
            .is_some_and(|t| t.eq_ignore_ascii_case("module"));
        let inline_source = self.doc.text_content(id);
        self.scripts.push(ScriptDescriptor {
            node_id: id,
            src,
            is_async,
            is_defer,
            is_module,
            inline_source,
        });
    }
}

fn is_head_element(tag: &str) -> bool {
    matches!(
        tag,
        "base" | "link" | "meta" | "title" | "style" | "script" | "noscript" | "template"
    )
}

fn is_table_internal(tag: &str) -> bool {
    matches!(
        tag,
        "caption"
            | "colgroup"
            | "col"
            | "tbody"
            | "thead"
            | "tfoot"
            | "tr"
            | "td"
            | "th"
            | "script"
            | "template"
    )
}

fn is_formatting_tag(tag: &str) -> bool {
    matches!(tag, "a" | "b" | "em" | "i" | "s" | "small" | "strong" | "u")
}

fn closes_paragraph(tag: &str) -> bool {
    matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "details"
            | "div"
            | "dl"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hr"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "table"
            | "ul"
    )
}

fn adjust_tag_name(raw: &str, ns: Namespace) -> String {
    if ns != Namespace::Svg {
        return raw.to_owned();
    }
    match raw {
        "foreignobject" => "foreignObject".to_owned(),
        "lineargradient" => "linearGradient".to_owned(),
        "radialgradient" => "radialGradient".to_owned(),
        "clippath" => "clipPath".to_owned(),
        "textpath" => "textPath".to_owned(),
        "fegaussianblur" => "feGaussianBlur".to_owned(),
        _ => raw.to_owned(),
    }
}

fn adjust_attributes(attrs: &[(String, String)], ns: Namespace) -> Vec<(String, String)> {
    attrs
        .iter()
        .map(|(k, v)| {
            let adjusted = match (ns, k.as_str()) {
                (Namespace::Svg, "viewbox") => "viewBox",
                (Namespace::Svg, "preserveaspectratio") => "preserveAspectRatio",
                (Namespace::Svg, "gradientunits") => "gradientUnits",
                (Namespace::Svg, "patternunits") => "patternUnits",
                (Namespace::MathMl, "definitionurl") => "definitionURL",
                _ => k.as_str(),
            };
            (adjusted.to_owned(), v.clone())
        })
        .collect()
}
