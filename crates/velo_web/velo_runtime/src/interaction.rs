//! Pointer, wheel and keyboard input: scrolling, links, form controls, find-in-page.
//! Coordinates arrive in physical pixels of the content area and are converted to CSS
//! pixels here, so callers never deal with the device scale.

use crate::loading::is_internal_url;
use crate::{Repaint, VeloNativeEngine};
use velo_dom::{Document, NodeId};
use velo_engine::{EngineError, EngineEvent, EngineInputSink, EngineResult, MouseButton};
use velo_layout::{BoxId, BoxKind, LayoutTree, OverflowMode, Rect, TextShaper, hit_test};
use velo_net::{HttpRequest, ParsedUrl};
use velo_paint::PaintCommand;
use velo_style::{Position, Rgba};

/// CSS pixels one arrow key press scrolls.
const LINE_SCROLL: f32 = 40.0;
/// Part of the old page that stays visible after PageUp / PageDown.
const PAGE_OVERLAP: f32 = 40.0;

/// Mouse cursor the page asks for at a point.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CursorKind {
    #[default]
    Arrow,
    Hand,
    Text,
}

/// Focus, caret and find-in-page state of the current document.
#[derive(Default)]
pub(crate) struct InputState {
    focused: Option<NodeId>,
    /// Caret position in characters inside the focused text control.
    caret: usize,
    find: Option<FindState>,
}

struct FindState {
    query: String,
    active: usize,
}

struct Match {
    owner: BoxId,
    rect: Rect,
}

impl InputState {
    /// Scrolls the text inside the focused control so the caret stays visible.
    pub(crate) fn reveal_caret(
        &self,
        doc: &Document,
        layout: &mut LayoutTree,
        shaper: &dyn TextShaper,
    ) {
        let Some((text_box, caret_x)) = self.caret_in_layout(doc, layout, shaper) else {
            return;
        };
        let Some(parent) = layout.get(text_box).parent else {
            return;
        };
        let overflow = caret_x + 1.0 - layout.get(parent).content_box.right();
        if overflow > 0.0 {
            layout.get_mut(text_box).border_box.x -= overflow;
        }
    }

    /// Text box of the focused single-line control and the caret's document x position.
    fn caret_in_layout(
        &self,
        doc: &Document,
        layout: &LayoutTree,
        shaper: &dyn TextShaper,
    ) -> Option<(BoxId, f32)> {
        let node = self.focused?;
        let control = layout.box_for_node(node)?;
        let &text_id = control.children.first()?;
        let text = layout.get(text_id);
        let value = shown_value(doc, node);
        let prefix: String = value.chars().take(self.caret).collect();
        let line = prefix.rsplit('\n').next().unwrap_or_default();
        let width = if line.is_empty() {
            0.0
        } else {
            shaper.measure_font(line, text.style.font()).width
        };
        Some((text_id, text.border_box.x + width))
    }

    /// Paints the caret and find-in-page highlights on top of the page.
    pub(crate) fn paint_overlay(
        &self,
        doc: &Document,
        layout: &LayoutTree,
        shaper: &dyn TextShaper,
        out: &mut Vec<PaintCommand>,
    ) {
        if let Some(find) = &self.find {
            for (index, found) in find_matches(layout, &find.query, shaper).iter().enumerate() {
                let fixed = layout.get(found.owner).style.position == Position::Fixed;
                let (dx, dy) = if fixed {
                    (0.0, 0.0)
                } else {
                    (layout.scroll_x, layout.scroll_y)
                };
                let r = found.rect;
                out.push(PaintCommand::FillRect {
                    rect: Rect::new(r.x - dx, r.y - dy, r.width, r.height),
                    color: if index == find.active {
                        Rgba::new(255, 140, 0, 140)
                    } else {
                        Rgba::new(255, 214, 0, 100)
                    },
                });
            }
        }
        if let Some((text_id, x)) = self.caret_in_layout(doc, layout, shaper) {
            let text = layout.get(text_id);
            let size = text.style.font_size;
            let line_height = text.style.line_height.max(size);
            let value = shown_value(doc, self.focused.unwrap_or(doc.root));
            let line = value
                .chars()
                .take(self.caret)
                .filter(|c| *c == '\n')
                .count() as f32;
            out.push(PaintCommand::FillRect {
                rect: Rect::new(
                    x - layout.scroll_x,
                    text.border_box.y - layout.scroll_y + line * line_height,
                    1.0,
                    line_height,
                ),
                color: Rgba::BLACK,
            });
        }
    }
}

/// Text a control displays: passwords are masked, so the caret must follow the mask.
fn shown_value(doc: &Document, node: NodeId) -> String {
    let value = doc.control_value(node);
    if doc
        .get_attribute(node, "type")
        .is_some_and(|t| t.eq_ignore_ascii_case("password"))
    {
        "\u{2022}".repeat(value.chars().count())
    } else {
        value
    }
}

fn find_matches(layout: &LayoutTree, query: &str, shaper: &dyn TextShaper) -> Vec<Match> {
    let needle: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    let mut matches = Vec::new();
    if needle.is_empty() {
        return matches;
    }
    for b in &layout.boxes {
        if !matches!(b.kind, BoxKind::Text(_)) {
            continue;
        }
        let font = b.style.font();
        for line in &b.text_lines {
            let chars: Vec<char> = line.text.chars().collect();
            let width = |range: &[char]| {
                let text: String = range.iter().collect();
                if text.is_empty() {
                    0.0
                } else {
                    shaper.measure_font(&text, font).width
                }
            };
            let mut start = 0;
            while start < chars.len() {
                let end = start + query.chars().count();
                let hit = chars.get(start..end).is_some_and(|slice| {
                    slice
                        .iter()
                        .flat_map(|c| c.to_lowercase())
                        .eq(needle.iter().copied())
                });
                if hit {
                    let x = width(&chars[..start]);
                    matches.push(Match {
                        owner: b.id,
                        rect: Rect::new(
                            b.border_box.x + line.x + x,
                            b.border_box.y + line.y,
                            width(&chars[start..end]),
                            line.height,
                        ),
                    });
                    start = end;
                } else {
                    start += 1;
                }
            }
        }
    }
    matches
}

/// Furthest scroll offsets at which the document still fills the viewport.
pub(crate) fn max_scroll(layout: &LayoutTree) -> (f32, f32) {
    fn extend(layout: &LayoutTree, id: BoxId, size: &mut (f32, f32)) {
        let b = layout.get(id);
        if b.style.position == Position::Fixed {
            return;
        }
        size.0 = size.0.max(b.border_box.right());
        size.1 = size.1.max(b.border_box.bottom() + b.style.margin.bottom);
        // Clipped content cannot be scrolled into view. The root and body propagate
        // their overflow to the viewport instead of clipping.
        let clips = b.style.overflow != OverflowMode::Visible
            && b.parent.is_some_and(|p| layout.get(p).parent.is_some());
        if !clips {
            for &child in &b.children {
                extend(layout, child, size);
            }
        }
    }
    let mut size = (0.0, 0.0);
    if let Some(root) = layout.root {
        extend(layout, root, &mut size);
    }
    (
        (size.0 - layout.viewport.width).max(0.0).floor(),
        (size.1 - layout.viewport.height).max(0.0).ceil(),
    )
}

fn closest(doc: &Document, start: NodeId, accept: impl Fn(&str) -> bool) -> Option<NodeId> {
    let mut cur = Some(start);
    while let Some(id) = cur {
        if doc.tag_name(id).is_some_and(&accept) {
            return Some(id);
        }
        cur = doc.node(id).parent;
    }
    None
}

fn input_type(doc: &Document, node: NodeId) -> String {
    doc.get_attribute(node, "type")
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn is_text_control(doc: &Document, node: NodeId) -> bool {
    match doc.tag_name(node) {
        Some("textarea") => true,
        Some("input") => !matches!(
            input_type(doc, node).as_str(),
            "checkbox" | "radio" | "submit" | "button" | "reset" | "hidden" | "file" | "image"
        ),
        _ => false,
    }
}

fn is_submit_control(doc: &Document, node: NodeId) -> bool {
    match doc.tag_name(node) {
        Some("button") => !matches!(input_type(doc, node).as_str(), "button" | "reset"),
        Some("input") => matches!(input_type(doc, node).as_str(), "submit" | "image"),
        _ => false,
    }
}

fn form_encode(pairs: &[(String, String)]) -> String {
    use std::fmt::Write;
    fn encode(text: &str, out: &mut String) {
        for byte in text.bytes() {
            match byte {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                    out.push(char::from(byte));
                }
                b' ' => out.push('+'),
                _ => {
                    let _ = write!(out, "%{byte:02X}");
                }
            }
        }
    }
    let mut out = String::new();
    for (name, value) in pairs {
        if !out.is_empty() {
            out.push('&');
        }
        encode(name, &mut out);
        out.push('=');
        encode(value, &mut out);
    }
    out
}

/// What a click or key press decided to do once the page's own handlers have run.
enum Action {
    Nothing,
    Repaint(Repaint),
    Open { url: ParsedUrl, new_tab: bool },
    Submit(Box<HttpRequest>),
}

impl VeloNativeEngine {
    fn run_action(&self, action: Action) -> EngineResult<()> {
        match action {
            Action::Nothing => Ok(()),
            Action::Repaint(level) => {
                self.repaint(level);
                Ok(())
            }
            Action::Open { url, new_tab: true } => {
                self.emit(EngineEvent::NewTabRequested {
                    url: url.to_string(),
                    background: false,
                });
                Ok(())
            }
            Action::Open { url, .. } => {
                let same_page = self.state.borrow().page.as_ref().is_some_and(|p| {
                    p.url.without_fragment() == url.without_fragment() && url.fragment.is_some()
                });
                if same_page {
                    let fragment = url.fragment.clone().unwrap_or_default();
                    self.scroll_to_fragment(&fragment);
                    Ok(())
                } else {
                    self.load_url(&url.to_string(), true)
                }
            }
            Action::Submit(request) => self.load_request(*request, true, false),
        }
    }

    pub(crate) fn scroll_to_fragment(&self, fragment: &str) {
        let target = {
            let st = self.state.borrow();
            st.page.as_ref().and_then(|p| {
                let doc = p.js.dom_document()?;
                let node = doc.nodes.iter().map(|n| n.id).find(|&id| {
                    doc.get_attribute(id, "id") == Some(fragment)
                        || (doc.tag_name(id) == Some("a")
                            && doc.get_attribute(id, "name") == Some(fragment))
                })?;
                Some(p.layout.box_for_node(node)?.border_box.y)
            })
        };
        if let Some(y) = target.or_else(|| fragment.is_empty().then_some(0.0)) {
            self.scroll_to(None, Some(y));
        }
    }

    /// Scrolls to a document position in CSS pixels, clamped to the content.
    fn scroll_to(&self, x: Option<f32>, y: Option<f32>) {
        let level = {
            let mut st = self.state.borrow_mut();
            let Some(page) = &st.page else {
                return;
            };
            let limit = max_scroll(&page.layout);
            // Sticky boxes move relative to the document while it scrolls.
            let has_sticky = page
                .layout
                .boxes
                .iter()
                .any(|b| b.style.position == Position::Sticky);
            let next = (
                x.unwrap_or(st.scroll_x).clamp(0.0, limit.0),
                y.unwrap_or(st.scroll_y).clamp(0.0, limit.1),
            );
            if next == (st.scroll_x, st.scroll_y) {
                return;
            }
            (st.scroll_x, st.scroll_y) = next;
            if has_sticky {
                Repaint::Layout
            } else {
                Repaint::Paint
            }
        };
        self.repaint(level);
    }

    /// Cursor to show at a physical-pixel position.
    #[must_use]
    pub fn cursor_at(&self, x: f32, y: f32) -> CursorKind {
        let st = self.state.borrow();
        let Some(page) = &st.page else {
            return CursorKind::Arrow;
        };
        let (Some(node), Some(doc)) = (
            hit_test(&page.layout, x / st.scale, y / st.scale),
            page.js.dom_document(),
        ) else {
            return CursorKind::Arrow;
        };
        if is_text_control(doc, node) {
            CursorKind::Text
        } else if closest(doc, node, |t| matches!(t, "button" | "select" | "summary")).is_some()
            || closest(doc, node, |t| t == "a")
                .is_some_and(|a| doc.get_attribute(a, "href").is_some())
            || is_submit_control(doc, node)
        {
            CursorKind::Hand
        } else {
            CursorKind::Arrow
        }
    }

    /// Whether a text field of the page currently receives typed characters.
    #[must_use]
    pub fn editing_text(&self) -> bool {
        self.state.borrow().input.focused.is_some()
    }

    /// Highlights `query` and moves to the next match. Returns `(active, total)`,
    /// counted from one; an empty query clears the highlights.
    pub fn find_text(&self, query: &str, forward: bool) -> (u32, u32) {
        let (result, target) = {
            let mut st = self.state.borrow_mut();
            let st = &mut *st;
            let Some(page) = &st.page else {
                return (0, 0);
            };
            if query.is_empty() {
                st.input.find = None;
                ((0, 0), None)
            } else {
                let matches = find_matches(&page.layout, query, &st.shaper);
                let total = matches.len();
                let active = match &st.input.find {
                    Some(prev) if prev.query == query && total > 0 => {
                        if forward {
                            (prev.active + 1) % total
                        } else {
                            (prev.active + total - 1) % total
                        }
                    }
                    // A new search starts at the first match below the current position.
                    _ => matches
                        .iter()
                        .position(|m| m.rect.y >= st.scroll_y)
                        .unwrap_or(0),
                };
                st.input.find = Some(FindState {
                    query: query.to_owned(),
                    active,
                });
                let position = if total == 0 { 0 } else { active as u32 + 1 };
                (
                    (position, total as u32),
                    matches.get(active).map(|m| m.rect),
                )
            }
        };
        self.repaint(Repaint::Paint);
        if let Some(rect) = target {
            let (top, height) = {
                let st = self.state.borrow();
                (st.scroll_y, st.css_viewport().height)
            };
            if rect.y < top || rect.bottom() > top + height {
                self.scroll_to(None, Some(rect.y - height / 3.0));
            }
        }
        result
    }

    /// Types text into the focused control. Returns whether the page consumed it.
    pub fn insert_text(&self, text: &str) -> EngineResult<bool> {
        self.edit_focused(|value, caret| {
            let at = value
                .char_indices()
                .nth(*caret)
                .map_or(value.len(), |(index, _)| index);
            value.insert_str(at, text);
            *caret += text.chars().count();
            true
        })
    }

    /// Applies `edit` to the focused control's value and caret, then fires `input`.
    fn edit_focused(
        &self,
        edit: impl FnOnce(&mut String, &mut usize) -> bool,
    ) -> EngineResult<bool> {
        let dirty = {
            let mut st = self.state.borrow_mut();
            let st = &mut *st;
            let (Some(node), Some(page)) = (st.input.focused, st.page.as_mut()) else {
                return Ok(false);
            };
            let Some(dom) = page.js.vm_mut().dom.as_mut() else {
                return Ok(false);
            };
            let mut value = dom.doc.control_value(node);
            let before = value.clone();
            st.input.caret = st.input.caret.min(value.chars().count());
            if !edit(&mut value, &mut st.input.caret) {
                return Ok(true);
            }
            if value != before {
                dom.doc.set_control_value(node, value);
                page.js
                    .dispatch_dom_event(node, "input")
                    .map_err(|e| EngineError::Render(e.to_string()))?;
                let _ = page.js.run_microtasks();
            }
            let dirty = page.js.is_dom_dirty();
            page.js.clear_dom_dirty();
            dirty
        };
        self.repaint(if dirty {
            Repaint::Style
        } else {
            Repaint::Layout
        });
        Ok(true)
    }

    /// Runs a key inside the focused text field. `None` means the key is not for it.
    fn text_field_key(&self, key: &str) -> Option<EngineResult<()>> {
        let (node, multiline) = {
            let st = self.state.borrow();
            let node = st.input.focused?;
            let doc = st.page.as_ref()?.js.dom_document()?;
            (node, doc.tag_name(node) == Some("textarea"))
        };
        let byte_at = |value: &str, caret: usize| {
            value
                .char_indices()
                .nth(caret)
                .map_or(value.len(), |(index, _)| index)
        };
        let outcome = match key {
            "Backspace" => self.edit_focused(|value, caret| {
                if *caret == 0 {
                    return false;
                }
                *caret -= 1;
                value.remove(byte_at(value, *caret));
                true
            }),
            "Delete" => self.edit_focused(|value, caret| {
                if *caret >= value.chars().count() {
                    return false;
                }
                value.remove(byte_at(value, *caret));
                true
            }),
            "ArrowLeft" => self.edit_focused(|_, caret| {
                *caret = caret.saturating_sub(1);
                true
            }),
            "ArrowRight" => self.edit_focused(|value, caret| {
                *caret = (*caret + 1).min(value.chars().count());
                true
            }),
            "Home" => self.edit_focused(|_, caret| {
                *caret = 0;
                true
            }),
            "End" => self.edit_focused(|value, caret| {
                *caret = value.chars().count();
                true
            }),
            "Enter" if multiline => self.insert_text("\n"),
            "Enter" => {
                let action = self.submit_action(node, None);
                return Some(self.run_action(action));
            }
            "Escape" => {
                self.set_focus(None);
                Ok(true)
            }
            "Tab" => {
                self.focus_next_field(node);
                Ok(true)
            }
            _ if key.chars().count() == 1 => self.insert_text(key),
            _ => return None,
        };
        Some(outcome.map(|_| ()))
    }

    fn set_focus(&self, node: Option<NodeId>) {
        {
            let mut st = self.state.borrow_mut();
            let st = &mut *st;
            if st.input.focused == node {
                return;
            }
            st.input.focused = node;
            for state in st.element_states.values_mut() {
                state.focus = false;
            }
            if let Some(id) = node {
                st.element_states.entry(id).or_default().focus = true;
                st.input.caret = st
                    .page
                    .as_ref()
                    .and_then(|p| p.js.dom_document())
                    .map_or(0, |doc| doc.control_value(id).chars().count());
            }
        }
        self.repaint(Repaint::Style);
    }

    fn focus_next_field(&self, current: NodeId) {
        let next = {
            let st = self.state.borrow();
            st.page
                .as_ref()
                .and_then(|p| p.js.dom_document())
                .and_then(|doc| {
                    let fields: Vec<NodeId> = doc
                        .nodes
                        .iter()
                        .map(|n| n.id)
                        .filter(|&id| is_text_control(doc, id))
                        .collect();
                    let index = fields.iter().position(|&id| id == current)?;
                    fields.get((index + 1) % fields.len()).copied()
                })
        };
        self.set_focus(next);
    }

    /// Fires `submit` on the owning form and builds its request unless a handler stops it.
    fn submit_action(&self, control: NodeId, submitter: Option<NodeId>) -> Action {
        let mut st = self.state.borrow_mut();
        let Some(page) = st.page.as_mut() else {
            return Action::Nothing;
        };
        let Some(form) = page
            .js
            .dom_document()
            .and_then(|doc| closest(doc, control, |t| t == "form"))
        else {
            return Action::Nothing;
        };
        match page.js.dispatch_dom_event(form, "submit") {
            Ok(true) => {
                let _ = page.js.run_microtasks();
                page.js.clear_dom_dirty();
                return Action::Repaint(Repaint::Style);
            }
            Ok(false) => {}
            Err(e) => page.script_errors.push(e.to_string()),
        }
        let _ = page.js.run_microtasks();
        let Some(doc) = page.js.dom_document() else {
            return Action::Nothing;
        };
        let mut data = doc.collect_form_data(form);
        if let Some(button) = submitter
            && let Some(name) = doc.get_attribute(button, "name").filter(|n| !n.is_empty())
        {
            let value = doc.get_attribute(button, "value").unwrap_or_default();
            let pair = (name.to_owned(), value.to_owned());
            if !data.contains(&pair) {
                data.push(pair);
            }
        }
        let action = doc.get_attribute(form, "action").unwrap_or_default();
        let Ok(mut url) = page.url.resolve(action) else {
            return Action::Nothing;
        };
        url.fragment = None;
        let body = form_encode(&data);
        let post = doc
            .get_attribute(form, "method")
            .is_some_and(|m| m.eq_ignore_ascii_case("post"));
        if !post {
            url.query = Some(body);
            return Action::Open {
                url,
                new_tab: false,
            };
        }
        let Ok(mut request) = HttpRequest::get(&url.to_string()) else {
            return Action::Nothing;
        };
        request.method = String::from("POST");
        request.headers.push((
            String::from("content-type"),
            String::from("application/x-www-form-urlencoded"),
        ));
        request.initiator_origin = Some(page.url.origin());
        request.body = body.into_bytes();
        Action::Submit(Box::new(request))
    }

    /// Runs page handlers and default actions for a click at a CSS-pixel position.
    fn click(&self, x: f32, y: f32, middle: bool) -> (Option<NodeId>, Action) {
        let mut st = self.state.borrow_mut();
        let Some(page) = st.page.as_mut() else {
            return (None, Action::Nothing);
        };
        let Some(node) = hit_test(&page.layout, x, y) else {
            return (None, Action::Nothing);
        };
        let prevented = !middle
            && match page.js.dispatch_dom_event(node, "click") {
                Ok(prevented) => prevented,
                Err(err) => {
                    page.script_errors.push(err.to_string());
                    false
                }
            };
        if let Err(err) = page.js.run_microtasks() {
            page.script_errors.push(err.to_string());
        }
        let dirty = page.js.is_dom_dirty();
        page.js.clear_dom_dirty();
        let fallback = if dirty {
            Action::Repaint(Repaint::Style)
        } else {
            Action::Nothing
        };
        if prevented {
            return (None, fallback);
        }
        let Some(doc) = page.js.dom_document() else {
            return (None, fallback);
        };
        let link = closest(doc, node, |t| t == "a").and_then(|a| {
            let href = doc.get_attribute(a, "href")?.trim();
            if href.is_empty() || is_internal_url(href) {
                return None;
            }
            let url = page.url.resolve(href).ok()?;
            let blank = doc.get_attribute(a, "target") == Some("_blank");
            Some((url, blank))
        });
        if let Some((url, blank)) = link {
            if middle {
                self.emit(EngineEvent::NewTabRequested {
                    url: url.to_string(),
                    background: true,
                });
                return (None, Action::Nothing);
            }
            return (
                None,
                Action::Open {
                    url,
                    new_tab: blank,
                },
            );
        }
        if middle {
            return (None, Action::Nothing);
        }
        if is_text_control(doc, node) {
            return (Some(node), fallback);
        }
        if let Some(button) = closest(doc, node, |t| matches!(t, "button" | "input"))
            && is_submit_control(doc, button)
        {
            drop(st);
            return (None, self.submit_action(button, Some(button)));
        }
        let kind = input_type(doc, node);
        let tag = doc.tag_name(node).map(str::to_owned);
        let Some(dom) = page.js.vm_mut().dom.as_mut() else {
            return (None, fallback);
        };
        match (tag.as_deref(), kind.as_str()) {
            (Some("input"), "checkbox") => {
                let checked = dom.doc.control_checked(node);
                dom.doc.set_control_checked(node, !checked);
            }
            (Some("input"), "radio") => dom.doc.set_control_checked(node, true),
            (Some("select"), _) => {
                let count = dom.doc.find_all_tags(node, "option").len().max(1);
                let next = (dom.doc.select_selected_index(node) + 1) % count;
                dom.doc.set_select_selected_index(node, next);
            }
            _ => return (None, fallback),
        }
        for event in ["input", "change"] {
            if let Err(e) = page.js.dispatch_dom_event(node, event) {
                page.script_errors.push(e.to_string());
            }
        }
        let _ = page.js.run_microtasks();
        page.js.clear_dom_dirty();
        (None, Action::Repaint(Repaint::Style))
    }
}

impl EngineInputSink for VeloNativeEngine {
    fn on_pointer_move(&self, x: f32, y: f32) -> EngineResult<()> {
        let restyle = {
            let mut st = self.state.borrow_mut();
            let (x, y) = (x / st.scale, y / st.scale);
            let Some(page) = st.page.as_ref() else {
                return Ok(());
            };
            let has_hover_rules = page.has_hover_rules;
            let hovered = hit_test(&page.layout, x, y);
            let previous = st
                .element_states
                .iter()
                .find_map(|(&id, s)| s.hover.then_some(id));
            if previous == hovered {
                false
            } else {
                for state in st.element_states.values_mut() {
                    state.hover = false;
                }
                if let Some(id) = hovered {
                    st.element_states.entry(id).or_default().hover = true;
                }
                has_hover_rules
            }
        };
        if restyle {
            self.repaint(Repaint::Style);
        }
        Ok(())
    }

    fn on_pointer_down(&self, x: f32, y: f32, button: MouseButton) -> EngineResult<()> {
        if button == MouseButton::Secondary {
            return Ok(());
        }
        let scale = self.state.borrow().scale;
        let middle = button == MouseButton::Middle;
        let (focus, action) = self.click(x / scale, y / scale, middle);
        if !middle {
            self.set_focus(focus);
        }
        self.run_action(action)
    }

    fn on_pointer_up(&self, _x: f32, _y: f32, _button: MouseButton) -> EngineResult<()> {
        Ok(())
    }

    fn on_wheel(&self, delta_x: f32, delta_y: f32) -> EngineResult<()> {
        let (x, y) = self.scroll_offset();
        self.scroll_to(Some(x + delta_x), Some(y + delta_y));
        Ok(())
    }

    fn on_key(&self, key: &str, pressed: bool) -> EngineResult<()> {
        if !pressed {
            return Ok(());
        }
        if let Some(outcome) = self.text_field_key(key) {
            return outcome;
        }
        let (x, y) = self.scroll_offset();
        let height = self.state.borrow().css_viewport().height;
        let page = (height - PAGE_OVERLAP).max(LINE_SCROLL);
        match key {
            "ArrowUp" => self.scroll_to(None, Some(y - LINE_SCROLL)),
            "ArrowDown" => self.scroll_to(None, Some(y + LINE_SCROLL)),
            "ArrowLeft" => self.scroll_to(Some(x - LINE_SCROLL), None),
            "ArrowRight" => self.scroll_to(Some(x + LINE_SCROLL), None),
            "PageUp" => self.scroll_to(None, Some(y - page)),
            "PageDown" | " " => self.scroll_to(None, Some(y + page)),
            "Home" => self.scroll_to(None, Some(0.0)),
            "End" => self.scroll_to(None, Some(f32::MAX)),
            _ => {}
        }
        Ok(())
    }
}
