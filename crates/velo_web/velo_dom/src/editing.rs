//! Form control state (`<input>`, `<textarea>`, `<select>`, `FormData`),
//! Custom Element name validation, `Range`/`Selection`, and `contenteditable` editing primitives.

use crate::arena::{Document, NodeData, NodeId};

/// Mutable live form-control state stored per form element in `Document::form_states`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FormControlState {
    pub value: Option<String>,
    pub checked: Option<bool>,
    pub selected_index: Option<usize>,
}

/// Live DOM text/node range (`start_container:start_offset` .. `end_container:end_offset`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DomRange {
    pub start_container: NodeId,
    pub start_offset: usize,
    pub end_container: NodeId,
    pub end_offset: usize,
}

impl DomRange {
    #[must_use]
    pub const fn collapsed(container: NodeId, offset: usize) -> Self {
        Self {
            start_container: container,
            start_offset: offset,
            end_container: container,
            end_offset: offset,
        }
    }

    #[must_use]
    pub const fn is_collapsed(&self) -> bool {
        self.start_container.0 == self.end_container.0 && self.start_offset == self.end_offset
    }
}

/// Document selection holding the active `DomRange` (caret or highlighted span).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DomSelection {
    pub range: Option<DomRange>,
}

/// Validates a Custom Element tag name per the WHATWG HTML Custom Elements v1 rules.
#[must_use]
pub fn is_valid_custom_element_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() || !name.contains('-') {
        return false;
    }
    if name
        .chars()
        .any(|c| c.is_ascii_uppercase() || c.is_whitespace())
    {
        return false;
    }
    !matches!(
        name,
        "annotation-xml"
            | "color-profile"
            | "font-face"
            | "font-face-src"
            | "font-face-uri"
            | "font-face-format"
            | "font-face-name"
            | "missing-glyph"
    )
}

impl Document {
    /// Returns the live `.value` of an `<input>`, `<textarea>`, or `<select>` element.
    #[must_use]
    pub fn control_value(&self, node: NodeId) -> String {
        if let Some(st) = self.form_states.get(&node)
            && let Some(val) = &st.value
        {
            return val.clone();
        }
        match self.tag_name(node) {
            Some("input") => self.get_attribute(node, "value").unwrap_or("").to_owned(),
            Some("textarea") => self.text_content(node),
            Some("select") => {
                let options = self.find_all_tags(node, "option");
                let idx = self.select_selected_index(node);
                options.get(idx).map_or_else(String::new, |&opt| {
                    self.get_attribute(opt, "value")
                        .map_or_else(|| self.text_content(opt), str::to_owned)
                })
            }
            _ => String::new(),
        }
    }

    /// Updates the live `.value` of an `<input>`, `<textarea>`, or `<select>` element.
    pub fn set_control_value(&mut self, node: NodeId, value: String) {
        if self.tag_name(node) == Some("select") {
            let options = self.find_all_tags(node, "option");
            let found_idx = options.iter().position(|&opt| {
                let opt_val = self
                    .get_attribute(opt, "value")
                    .map_or_else(|| self.text_content(opt), str::to_owned);
                opt_val == value
            });
            let entry = self.form_states.entry(node).or_default();
            entry.selected_index = found_idx;
            entry.value = Some(value);
            return;
        }
        self.form_states.entry(node).or_default().value = Some(value);
    }

    /// Returns the live `.checked` state of a checkbox/radio `<input>`.
    #[must_use]
    pub fn control_checked(&self, node: NodeId) -> bool {
        if let Some(st) = self.form_states.get(&node)
            && let Some(c) = st.checked
        {
            return c;
        }
        self.get_attribute(node, "checked").is_some()
    }

    /// Updates the live `.checked` state of a checkbox/radio `<input>`.
    pub fn set_control_checked(&mut self, node: NodeId, checked: bool) {
        self.form_states.entry(node).or_default().checked = Some(checked);
    }

    /// Returns the selected `<option>` index of a `<select>` element.
    #[must_use]
    pub fn select_selected_index(&self, node: NodeId) -> usize {
        if let Some(st) = self.form_states.get(&node)
            && let Some(idx) = st.selected_index
        {
            return idx;
        }
        let options = self.find_all_tags(node, "option");
        options
            .iter()
            .position(|&opt| self.get_attribute(opt, "selected").is_some())
            .unwrap_or(0)
    }

    /// Updates the selected `<option>` index of a `<select>` element.
    pub fn set_select_selected_index(&mut self, node: NodeId, index: usize) {
        let options = self.find_all_tags(node, "option");
        let val = options.get(index).map(|&opt| {
            self.get_attribute(opt, "value")
                .map_or_else(|| self.text_content(opt), str::to_owned)
        });
        let entry = self.form_states.entry(node).or_default();
        entry.selected_index = Some(index);
        if let Some(v) = val {
            entry.value = Some(v);
        }
    }

    /// Collects `(name, value)` entries from all enabled named form controls inside `form`.
    #[must_use]
    pub fn collect_form_data(&self, form: NodeId) -> Vec<(String, String)> {
        let mut out = Vec::new();
        self.collect_form_controls(form, &mut out);
        out
    }

    fn collect_form_controls(&self, node: NodeId, out: &mut Vec<(String, String)>) {
        for child in self.children(node) {
            if let Some(tag) = self.tag_name(child)
                && matches!(tag, "input" | "textarea" | "select")
                && self.get_attribute(child, "disabled").is_none()
                && let Some(name) = self.get_attribute(child, "name")
                && !name.is_empty()
            {
                let include = if tag == "input" {
                    let ty = self
                        .get_attribute(child, "type")
                        .unwrap_or("text")
                        .to_ascii_lowercase();
                    if matches!(ty.as_str(), "checkbox" | "radio") {
                        self.control_checked(child)
                    } else {
                        !matches!(ty.as_str(), "submit" | "button" | "reset")
                    }
                } else {
                    true
                };
                if include {
                    let val = if tag == "input"
                        && matches!(
                            self.get_attribute(child, "type")
                                .unwrap_or("")
                                .to_ascii_lowercase()
                                .as_str(),
                            "checkbox" | "radio"
                        )
                        && self.get_attribute(child, "value").is_none()
                        && self
                            .form_states
                            .get(&child)
                            .and_then(|s| s.value.as_ref())
                            .is_none()
                    {
                        String::from("on")
                    } else {
                        self.control_value(child)
                    };
                    out.push((name.to_owned(), val));
                }
            }
            self.collect_form_controls(child, out);
        }
    }

    /// Returns `true` if `node` (or an ancestor) has `contenteditable="true"` or `""`.
    #[must_use]
    pub fn is_content_editable(&self, node: NodeId) -> bool {
        let mut cur = Some(node);
        while let Some(id) = cur {
            if let Some(attr) = self.get_attribute(id, "contenteditable") {
                if attr.eq_ignore_ascii_case("false") {
                    return false;
                }
                if attr.is_empty()
                    || attr.eq_ignore_ascii_case("true")
                    || attr.eq_ignore_ascii_case("plaintext-only")
                {
                    return true;
                }
            }
            cur = self.flat_tree_parent(id);
        }
        false
    }

    /// Extracts the selected text described by `range`.
    #[must_use]
    pub fn range_to_string(&self, range: DomRange) -> String {
        if range.start_container == range.end_container {
            if let NodeData::Text(t) = &self.node(range.start_container).data {
                let chars: Vec<char> = t.chars().collect();
                let start = range.start_offset.min(chars.len());
                let end = range.end_offset.min(chars.len()).max(start);
                return chars[start..end].iter().collect();
            }
            let children = self.children(range.start_container);
            let start = range.start_offset.min(children.len());
            let end = range.end_offset.min(children.len()).max(start);
            let mut out = String::new();
            for &c in &children[start..end] {
                out.push_str(&self.text_content(c));
            }
            return out;
        }
        // Fallback across two text nodes: concatenate tail of start + head of end
        let mut out = String::new();
        if let NodeData::Text(t) = &self.node(range.start_container).data {
            let chars: Vec<char> = t.chars().collect();
            let s = range.start_offset.min(chars.len());
            out.extend(&chars[s..]);
        }
        if let NodeData::Text(t) = &self.node(range.end_container).data {
            let chars: Vec<char> = t.chars().collect();
            let e = range.end_offset.min(chars.len());
            out.extend(&chars[..e]);
        }
        out
    }

    /// Deletes the text inside `range` and returns the collapsed caret `DomRange`.
    pub fn range_delete_contents(&mut self, range: DomRange) -> DomRange {
        if range.start_container == range.end_container {
            if let NodeData::Text(t) = &mut self.node_mut(range.start_container).data {
                let chars: Vec<char> = t.chars().collect();
                let start = range.start_offset.min(chars.len());
                let end = range.end_offset.min(chars.len()).max(start);
                let mut rebuilt = String::with_capacity(t.len());
                rebuilt.extend(&chars[..start]);
                rebuilt.extend(&chars[end..]);
                *t = rebuilt;
                return DomRange::collapsed(range.start_container, start);
            }
            let children = self.children(range.start_container);
            let start = range.start_offset.min(children.len());
            let end = range.end_offset.min(children.len()).max(start);
            for &c in &children[start..end] {
                self.detach(c);
            }
            return DomRange::collapsed(range.start_container, start);
        }
        DomRange::collapsed(range.start_container, range.start_offset)
    }

    /// Ensures a text node exists for caret editing inside `container` and returns `(text_node, char_offset)`.
    pub fn ensure_editable_text_node(
        &mut self,
        container: NodeId,
        offset: usize,
    ) -> (NodeId, usize) {
        if matches!(self.node(container).data, NodeData::Text(_)) {
            let len = match &self.node(container).data {
                NodeData::Text(t) => t.chars().count(),
                _ => 0,
            };
            return (container, offset.min(len));
        }
        let children = self.children(container);
        if let Some(&first_text) = children
            .iter()
            .find(|&&c| matches!(self.node(c).data, NodeData::Text(_)))
        {
            let len = match &self.node(first_text).data {
                NodeData::Text(t) => t.chars().count(),
                _ => 0,
            };
            return (first_text, offset.min(len));
        }
        let tn = self.create_text("");
        self.append_child(container, tn);
        (tn, 0)
    }

    /// Inserts `text` at `range` (replacing any non-collapsed selection) and returns the new caret range.
    pub fn edit_insert_text(&mut self, range: DomRange, text: &str) -> (DomRange, NodeId, String) {
        let collapsed = if range.is_collapsed() {
            range
        } else {
            self.range_delete_contents(range)
        };
        let (text_node, char_off) =
            self.ensure_editable_text_node(collapsed.start_container, collapsed.start_offset);
        let old_text = match &self.node(text_node).data {
            NodeData::Text(t) => t.clone(),
            _ => String::new(),
        };
        let insert_chars = text.chars().count();
        if let NodeData::Text(t) = &mut self.node_mut(text_node).data {
            let chars: Vec<char> = t.chars().collect();
            let pos = char_off.min(chars.len());
            let mut rebuilt = String::with_capacity(t.len() + text.len());
            rebuilt.extend(&chars[..pos]);
            rebuilt.push_str(text);
            rebuilt.extend(&chars[pos..]);
            *t = rebuilt;
        }
        let next_off = char_off + insert_chars;
        (
            DomRange::collapsed(text_node, next_off),
            text_node,
            old_text,
        )
    }

    /// Deletes one character backward from a collapsed caret (or deletes the active selection).
    pub fn edit_delete_backward(&mut self, range: DomRange) -> (DomRange, NodeId, String) {
        if !range.is_collapsed() {
            let old = match &self.node(range.start_container).data {
                NodeData::Text(t) => t.clone(),
                _ => String::new(),
            };
            let next = self.range_delete_contents(range);
            return (next, next.start_container, old);
        }
        let (text_node, char_off) =
            self.ensure_editable_text_node(range.start_container, range.start_offset);
        let old_text = match &self.node(text_node).data {
            NodeData::Text(t) => t.clone(),
            _ => String::new(),
        };
        if char_off == 0 {
            return (DomRange::collapsed(text_node, 0), text_node, old_text);
        }
        if let NodeData::Text(t) = &mut self.node_mut(text_node).data {
            let chars: Vec<char> = t.chars().collect();
            let del_pos = (char_off - 1).min(chars.len().saturating_sub(1));
            let mut rebuilt = String::with_capacity(t.len());
            rebuilt.extend(&chars[..del_pos]);
            if del_pos + 1 < chars.len() {
                rebuilt.extend(&chars[del_pos + 1..]);
            }
            *t = rebuilt;
        }
        (
            DomRange::collapsed(text_node, char_off - 1),
            text_node,
            old_text,
        )
    }
}
