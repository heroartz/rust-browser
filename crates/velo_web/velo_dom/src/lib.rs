//! `velo-dom` — Cycle-free Arena DOM, `Atom` string interner, character-reference
//! decoder, pull-based HTML5 tokenizer, HTML5 tree builder, Shadow DOM v1 (with
//! Declarative Shadow DOM, `<slot>` distribution, Flat Tree, event retargeting),
//! Custom Element validation, Form controls, and `Range`/`Selection`/`contenteditable` editing.

pub mod arena;
pub mod atom;
pub mod editing;
pub mod entities;
pub mod shadow;
pub mod tokenizer;
pub mod tree_builder;

pub use arena::{
    Attribute, Document, ElementData, Namespace, NodeData, NodeId, NodeRecord, QuirksMode,
    ShadowRootData, ShadowRootMode,
};
pub use atom::{Atom, AtomInterner};
pub use editing::{DomRange, DomSelection, FormControlState, is_valid_custom_element_name};
pub use entities::{EntityResolver, decode_entities, decode_entities_with};
pub use tokenizer::{Token, Tokenizer, TokenizerState};
pub use tree_builder::{ParseOutput, ScriptDescriptor, parse_fragment, parse_html};

/// Attaches a ShadowRoot (`open` or `closed`) to `host` per Shadow DOM v1.
pub fn attach_shadow(doc: &mut Document, host: NodeId, open: bool) -> Result<NodeId, &'static str> {
    let mode = if open {
        ShadowRootMode::Open
    } else {
        ShadowRootMode::Closed
    };
    doc.attach_shadow(host, mode)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn doctype_sets_no_quirks_quirks_and_limited_quirks() {
        let standard = parse_html("<!DOCTYPE html><p>ok</p>");
        assert_eq!(standard.document.quirks_mode, QuirksMode::NoQuirks);

        let quirks = parse_html("<!DOCTYPE bogus><p>q</p>");
        assert_eq!(quirks.document.quirks_mode, QuirksMode::Quirks);

        let limited =
            parse_html("<!DOCTYPE html PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\"><p>l</p>");
        assert_eq!(limited.document.quirks_mode, QuirksMode::LimitedQuirks);
    }

    #[test]
    fn implicit_html_head_and_body_created_for_bare_text() {
        let out = parse_html("Hello Velo");
        let doc = &out.document;
        let html = doc.find_first_tag(doc.root, "html").expect("html");
        assert!(doc.find_first_tag(html, "head").is_some());
        let body = doc.find_first_tag(html, "body").expect("body");
        assert_eq!(doc.text_content(body), "Hello Velo");
    }

    #[test]
    fn duplicate_html_and_body_tags_merge_missing_attributes() {
        let out = parse_html(
            "<html lang=\"tr\"><body class=\"a\"><html lang=\"en\" dir=\"ltr\"><body class=\"b\" id=\"main\">hi</body></html>",
        );
        let doc = &out.document;
        let html = doc.find_first_tag(doc.root, "html").expect("html");
        assert_eq!(doc.get_attribute(html, "lang"), Some("tr"));
        assert_eq!(doc.get_attribute(html, "dir"), Some("ltr"));
        let body = doc.find_first_tag(doc.root, "body").expect("body");
        assert_eq!(doc.get_attribute(body, "class"), Some("a"));
        assert_eq!(doc.get_attribute(body, "id"), Some("main"));
    }

    #[test]
    fn void_elements_do_not_capture_following_siblings() {
        let out =
            parse_html("<div><img src=\"a.png\"><br><input disabled><span>after</span></div>");
        let doc = &out.document;
        let div = doc.find_first_tag(doc.root, "div").expect("div");
        let children = doc.children(div);
        assert_eq!(children.len(), 4);
        assert_eq!(doc.tag_name(children[0]), Some("img"));
        assert_eq!(doc.tag_name(children[1]), Some("br"));
        assert_eq!(doc.tag_name(children[2]), Some("input"));
        assert_eq!(doc.get_attribute(children[2], "disabled"), Some(""));
        assert_eq!(doc.tag_name(children[3]), Some("span"));
        assert_eq!(doc.text_content(children[3]), "after");
    }

    #[test]
    fn paragraphs_auto_close_on_block_elements() {
        let out = parse_html("<p>first<p>second<div>block</div><p>third<h1>heading</h1>");
        let doc = &out.document;
        let ps = doc.find_all_tags(doc.root, "p");
        assert_eq!(ps.len(), 3);
        assert_eq!(doc.text_content(ps[0]), "first");
        assert_eq!(doc.text_content(ps[1]), "second");
        assert_eq!(doc.text_content(ps[2]), "third");
    }

    #[test]
    fn stray_closing_p_creates_empty_paragraph() {
        let out = parse_html("<div></p></div>");
        let doc = &out.document;
        let div = doc.find_first_tag(doc.root, "div").expect("div");
        let p = doc.find_first_tag(div, "p").expect("empty p");
        assert_eq!(doc.children(p), Vec::<NodeId>::new());
    }

    #[test]
    fn list_definition_and_select_implied_closures() {
        let out = parse_html(
            "<ul><li>one<li>two</ul><dl><dt>k1<dd>v1<dt>k2<dd>v2</dl><select><option>a<option>b</select>",
        );
        let doc = &out.document;
        let lis = doc.find_all_tags(doc.root, "li");
        assert_eq!(lis.len(), 2);
        assert_eq!(doc.text_content(lis[0]), "one");
        assert_eq!(doc.text_content(lis[1]), "two");

        assert_eq!(doc.find_all_tags(doc.root, "dt").len(), 2);
        assert_eq!(doc.find_all_tags(doc.root, "dd").len(), 2);
        let opts = doc.find_all_tags(doc.root, "option");
        assert_eq!(opts.len(), 2);
        assert_eq!(doc.text_content(opts[1]), "b");
    }

    #[test]
    fn misnested_formatting_tags_reopen_inner_formatting() {
        let out = parse_html("<p><b><i>1</b>2</i></p>");
        let doc = &out.document;
        let p = doc.find_first_tag(doc.root, "p").expect("p");
        assert_eq!(doc.inner_html(p), "<b><i>1</i></b><i>2</i>");
    }

    #[test]
    fn table_scaffolds_tbody_and_rows_automatically() {
        let out = parse_html("<table><td>A<td>B<tr><td>C</table>");
        let doc = &out.document;
        let table = doc.find_first_tag(doc.root, "table").expect("table");
        let tbody = doc.find_first_tag(table, "tbody").expect("tbody");
        let rows = doc.find_all_tags(tbody, "tr");
        assert_eq!(rows.len(), 2);
        assert_eq!(doc.find_all_tags(rows[0], "td").len(), 2);
        assert_eq!(doc.find_all_tags(rows[1], "td").len(), 1);
    }

    #[test]
    fn foster_placement_moves_misplaced_table_nodes_before_table() {
        let out = parse_html(
            "<div><table><span>misplaced</span>hello<tr><td>cell</td></tr></table></div>",
        );
        let doc = &out.document;
        let div = doc.find_first_tag(doc.root, "div").expect("div");
        let children = doc.children(div);
        assert_eq!(doc.tag_name(children[0]), Some("span"));
        assert_eq!(doc.text_content(children[0]), "misplaced");
        assert!(matches!(&doc.node(children[1]).data, NodeData::Text(t) if t == "hello"));
        assert_eq!(doc.tag_name(children[2]), Some("table"));
    }

    #[test]
    fn template_stores_children_in_inert_fragment() {
        let out = parse_html("<template id=\"t\"><p>inside</p></template>");
        let doc = &out.document;
        let tpl = doc.find_first_tag(doc.root, "template").expect("template");
        // Direct children of `<template>` remain empty; content lives in `template_contents`
        assert_eq!(doc.children(tpl), Vec::<NodeId>::new());
        let frag = match &doc.node(tpl).data {
            NodeData::Element(el) => el.template_contents.expect("template fragment"),
            _ => panic!("expected element"),
        };
        let p = doc.find_first_tag(frag, "p").expect("p inside template");
        assert_eq!(doc.text_content(p), "inside");
    }

    #[test]
    fn rawtext_rcdata_script_and_plaintext_modes() {
        let out = parse_html(
            "<title>A &amp; <b>B</b></title><style>a > b &amp; c</style><textarea>&lt;x&gt;</textarea><script>const x = '<div>1</div>';</script>",
        );
        let doc = &out.document;
        let title = doc.find_first_tag(doc.root, "title").expect("title");
        assert_eq!(doc.text_content(title), "A & <b>B</b>");

        let style = doc.find_first_tag(doc.root, "style").expect("style");
        assert_eq!(doc.text_content(style), "a > b &amp; c");

        let ta = doc.find_first_tag(doc.root, "textarea").expect("textarea");
        assert_eq!(doc.text_content(ta), "<x>");

        let sc = doc.find_first_tag(doc.root, "script").expect("script");
        assert_eq!(doc.text_content(sc), "const x = '<div>1</div>';");
    }

    #[test]
    fn script_descriptor_captures_module_async_defer_and_src() {
        let out = parse_html(
            "<script type=\"module\" async defer src=\"/app.js\"></script><script>let n = 42;</script>",
        );
        assert_eq!(out.scripts.len(), 2);
        assert!(out.scripts[0].is_module);
        assert!(out.scripts[0].is_async);
        assert!(out.scripts[0].is_defer);
        assert_eq!(out.scripts[0].src.as_deref(), Some("/app.js"));
        assert_eq!(out.scripts[1].inline_source, "let n = 42;");
    }

    #[test]
    fn plaintext_consumes_rest_of_input_literally() {
        let out = parse_html("<plaintext><b>not a tag</b> &amp;");
        let doc = &out.document;
        let pt = doc
            .find_first_tag(doc.root, "plaintext")
            .expect("plaintext");
        assert_eq!(doc.text_content(pt), "<b>not a tag</b> &amp;");
    }

    #[test]
    fn entity_decoding_handles_named_numeric_c1_surrogate_and_legacy() {
        assert_eq!(
            decode_entities("&amp; &lt; &gt; &quot; &apos; &nbsp;", false),
            "& < > \" ' \u{00A0}"
        );
        assert_eq!(
            decode_entities("&#65;&#x42;&#128;&#0;&#xD800;", false),
            "AB\u{20AC}\u{FFFD}\u{FFFD}"
        );
        // Legacy semicolon-less entities work in text but not when followed by `=` in attributes
        assert_eq!(decode_entities("a&ampb", false), "a&ampb");
        assert_eq!(decode_entities("a&amp b", false), "a& b");
        assert_eq!(decode_entities("?x=1&copy=2", true), "?x=1&copy=2");
    }

    #[test]
    fn svg_and_mathml_namespaces_and_case_adjustments() {
        let out = parse_html(
            "<svg viewbox=\"0 0 24 24\"><lineargradient/><foreignobject><p>html</p></foreignobject></svg><math><mi>x</mi></math>",
        );
        let doc = &out.document;
        let svg = doc.find_first_tag(doc.root, "svg").expect("svg");
        assert_eq!(doc.namespace(svg), Some(Namespace::Svg));
        assert_eq!(doc.get_attribute(svg, "viewBox"), Some("0 0 24 24"));

        let grad = doc
            .find_first_tag(svg, "linearGradient")
            .expect("linearGradient");
        assert_eq!(doc.namespace(grad), Some(Namespace::Svg));

        let fo = doc
            .find_first_tag(svg, "foreignObject")
            .expect("foreignObject");
        let p = doc.find_first_tag(fo, "p").expect("p inside foreignObject");
        assert_eq!(doc.namespace(p), Some(Namespace::Html));

        let math = doc.find_first_tag(doc.root, "math").expect("math");
        assert_eq!(doc.namespace(math), Some(Namespace::MathMl));
        let mi = doc.find_first_tag(math, "mi").expect("mi");
        assert_eq!(doc.namespace(mi), Some(Namespace::MathMl));
    }

    #[test]
    fn comments_abrupt_and_bogus_handled_cleanly() {
        let out = parse_html("<!-- normal --><!--><!---><?xml version=\"1.0\"?><p>ok</p>");
        let doc = &out.document;
        let mut comment_count = 0_usize;
        for rec in &doc.nodes {
            if matches!(rec.data, NodeData::Comment(_)) {
                comment_count += 1;
            }
        }
        assert_eq!(comment_count, 4);
    }

    #[test]
    fn attribute_quoting_and_first_duplicate_wins() {
        let out = parse_html(
            "<a href='https://a.test' href=\"https://b.test\" data-x=unquoted title=\"a &quot;b&quot;\">link</a>",
        );
        let doc = &out.document;
        let a = doc.find_first_tag(doc.root, "a").expect("a");
        assert_eq!(doc.get_attribute(a, "href"), Some("https://a.test"));
        assert_eq!(doc.get_attribute(a, "data-x"), Some("unquoted"));
        assert_eq!(doc.get_attribute(a, "title"), Some("a \"b\""));
    }

    #[test]
    fn parse_fragment_and_inner_outer_html_roundtrip() {
        let (doc, frag) = parse_fragment("div", "<span class=\"x\">hi &amp; bye</span><br>");
        assert_eq!(
            doc.inner_html(frag),
            "<span class=\"x\">hi &amp; bye</span><br>"
        );
        let span = doc.find_first_tag(frag, "span").expect("span");
        assert_eq!(
            doc.outer_html(span),
            "<span class=\"x\">hi &amp; bye</span>"
        );
    }

    #[test]
    fn atom_interner_deduplicates_strings() {
        let mut interner = AtomInterner::new();
        let a1 = interner.intern("div");
        let a2 = interner.intern("div");
        let b = interner.intern("span");
        assert_eq!(a1, a2);
        assert_ne!(a1, b);
        assert_eq!(interner.resolve(a1), "div");
        assert_eq!(interner.len(), 2);
    }

    #[test]
    fn nested_template_keeps_separate_inert_fragments() {
        let out = parse_html(
            "<template id=\"outer\"><template id=\"inner\"><span>deep</span></template></template>",
        );
        let doc = &out.document;
        let outer = doc.find_first_tag(doc.root, "template").expect("outer");
        let outer_frag = match &doc.node(outer).data {
            NodeData::Element(el) => el.template_contents.expect("outer frag"),
            _ => panic!("expected element"),
        };
        let inner = doc.find_first_tag(outer_frag, "template").expect("inner");
        let inner_frag = match &doc.node(inner).data {
            NodeData::Element(el) => el.template_contents.expect("inner frag"),
            _ => panic!("expected element"),
        };
        assert_eq!(doc.text_content(inner_frag), "deep");
    }

    #[test]
    fn script_escaped_and_double_escaped_regions_stay_inside_script() {
        let out = parse_html("<script><!-- var s = '<script></script>'; --></script><p>after</p>");
        let doc = &out.document;
        let sc = doc.find_first_tag(doc.root, "script").expect("script");
        assert!(doc.text_content(sc).contains("<script></script>"));
        let p = doc.find_first_tag(doc.root, "p").expect("p");
        assert_eq!(doc.text_content(p), "after");
    }

    #[test]
    fn svg_cdata_section_becomes_text_only_in_foreign_content() {
        let out = parse_html("<svg><![CDATA[a < b & c]]></svg>");
        let doc = &out.document;
        let svg = doc.find_first_tag(doc.root, "svg").expect("svg");
        assert_eq!(doc.text_content(svg), "a < b & c");
    }

    #[test]
    fn crlf_and_cr_line_endings_normalize_to_lf() {
        let out = parse_html("<pre>a\r\nb\rc</pre>");
        let doc = &out.document;
        let pre = doc.find_first_tag(doc.root, "pre").expect("pre");
        assert_eq!(doc.text_content(pre), "a\nb\nc");
    }

    #[test]
    fn null_bytes_in_rawtext_and_attributes_replace_with_fffd() {
        let out = parse_html("<div title=\"a\0b\"><style>x\0y</style></div>");
        let doc = &out.document;
        let div = doc.find_first_tag(doc.root, "div").expect("div");
        assert_eq!(doc.get_attribute(div, "title"), Some("a\u{FFFD}b"));
        let style = doc.find_first_tag(div, "style").expect("style");
        assert_eq!(doc.text_content(style), "x\u{FFFD}y");
    }

    #[test]
    fn unclosed_tags_and_truncated_markup_at_eof_never_panic() {
        let inputs = [
            "",
            "<",
            "</",
            "<!-- unclosed comment",
            "<!DOCTYPE",
            "<div class=\"unterminated",
            "<div><span><b><i>unclosed",
            "<table><tr><td>cell",
        ];
        for html in inputs {
            let out = parse_html(html);
            assert!(
                out.document
                    .find_first_tag(out.document.root, "body")
                    .is_some()
            );
        }
    }

    #[test]
    fn table_sections_close_previous_sections_cleanly() {
        let out = parse_html("<table><thead><tr><th>H<tbody><tr><td>B<tfoot><tr><td>F</table>");
        let doc = &out.document;
        let table = doc.find_first_tag(doc.root, "table").expect("table");
        let kids = doc.children(table);
        assert_eq!(kids.len(), 3);
        assert_eq!(doc.tag_name(kids[0]), Some("thead"));
        assert_eq!(doc.tag_name(kids[1]), Some("tbody"));
        assert_eq!(doc.tag_name(kids[2]), Some("tfoot"));
    }

    #[test]
    fn external_entity_resolver_extends_named_entities() {
        struct CustomEntities;
        impl EntityResolver for CustomEntities {
            fn lookup_named(&self, name: &str) -> Option<&str> {
                match name {
                    "hearts" => Some("\u{2665}"),
                    _ => None,
                }
            }
        }
        assert_eq!(
            decode_entities_with("Velo &hearts; Rust", false, Some(&CustomEntities)),
            "Velo \u{2665} Rust"
        );
    }

    #[test]
    fn arena_detach_and_reparent_preserve_sibling_links() {
        let mut doc = Document::new();
        let a = doc.create_element("div", Namespace::Html, &[]);
        let b = doc.create_element("section", Namespace::Html, &[]);
        let c1 = doc.create_element("p", Namespace::Html, &[]);
        let c2 = doc.create_element("span", Namespace::Html, &[]);
        doc.append_child(doc.root, a);
        doc.append_child(doc.root, b);
        doc.append_child(a, c1);
        doc.append_child(a, c2);
        doc.reparent_children(a, b);
        assert_eq!(doc.children(a), Vec::<NodeId>::new());
        assert_eq!(doc.children(b), vec![c1, c2]);
        doc.detach(c1);
        assert_eq!(doc.children(b), vec![c2]);
        assert_eq!(doc.node(c2).prev_sibling, None);
    }

    #[test]
    fn parse_fragment_in_svg_context_uses_svg_namespace() {
        let (doc, frag) = parse_fragment("svg", "<circle r=\"5\"/><lineargradient/>");
        let kids = doc.children(frag);
        assert_eq!(kids.len(), 2);
        assert_eq!(doc.namespace(kids[0]), Some(Namespace::Svg));
        assert_eq!(doc.tag_name(kids[1]), Some("linearGradient"));
    }

    #[test]
    fn declarative_shadow_dom_slots_flat_tree_and_retargeting() {
        let out = parse_html(
            r#"<div id="host"><template shadowrootmode="open"><header><slot name="title">Fallback</slot></header><main><slot><em id="fb">Empty</em></slot></main><button id="inner">Go</button></template><h1 slot="title" id="t">Hello</h1><p id="unslotted" slot="missing">Hidden</p></div>"#,
        );
        let doc = &out.document;
        let host = doc.find_first_tag(doc.root, "div").expect("host");
        let sr = doc.shadow_root(host).expect("declarative shadow root");
        assert_eq!(
            doc.shadow_root_data(sr).map(|d| d.mode),
            Some(ShadowRootMode::Open)
        );
        // `<template shadowrootmode>` itself is removed from light DOM
        assert!(doc.find_first_tag(host, "template").is_none());

        let title_slot = doc.find_slot_by_name(sr, "title").expect("title slot");
        let default_slot = doc.find_slot_by_name(sr, "").expect("default slot");
        let h1 = doc.find_first_tag(host, "h1").expect("h1");
        assert_eq!(doc.assigned_elements(title_slot, false), vec![h1]);
        assert_eq!(doc.assigned_slot(h1), Some(title_slot));
        // Default slot has no light children -> `flatten: true` returns fallback `<em id="fb">`
        let fb = doc.find_first_tag(sr, "em").expect("fallback em");
        assert_eq!(
            doc.assigned_elements(default_slot, false),
            Vec::<NodeId>::new()
        );
        assert_eq!(doc.assigned_elements(default_slot, true), vec![fb]);

        // Flat tree of host yields shadow root children (`header`, `main`, `button`)
        let flat_host = doc.flat_tree_children(host);
        assert_eq!(flat_host.len(), 3);
        assert_eq!(doc.flat_tree_children(title_slot), vec![h1]);
        assert_eq!(doc.flat_tree_children(default_slot), vec![fb]);

        // Event retargeting & composedPath from inside shadow root
        let inner_btn = doc.find_first_tag(sr, "button").expect("inner button");
        let body = doc.find_first_tag(doc.root, "body").expect("body");
        assert_eq!(doc.retarget(inner_btn, inner_btn), inner_btn);
        assert_eq!(doc.retarget(inner_btn, sr), inner_btn);
        assert_eq!(doc.retarget(inner_btn, host), host);
        assert_eq!(doc.retarget(inner_btn, body), host);

        let composed = doc.composed_path(inner_btn, true);
        assert!(composed.contains(&sr));
        assert!(composed.contains(&host));
        assert!(composed.contains(&body));

        let non_composed = doc.composed_path(inner_btn, false);
        assert!(non_composed.contains(&sr));
        assert!(!non_composed.contains(&host));
    }

    #[test]
    fn custom_element_names_forms_and_contenteditable_editing_work() {
        assert!(is_valid_custom_element_name("yt-video-card"));
        assert!(is_valid_custom_element_name("wa-chat-item"));
        assert!(!is_valid_custom_element_name("card"));
        assert!(!is_valid_custom_element_name("My-Card"));
        assert!(!is_valid_custom_element_name("font-face"));

        let mut out = parse_html(
            r#"<form id="f"><input name="user" value="alice"><input type="checkbox" name="ok" checked><select name="lang"><option value="en">EN</option><option value="tr" selected>TR</option></select></form><div id="ed" contenteditable="true">Hi</div>"#,
        );
        let doc = &mut out.document;
        let form = doc.find_first_tag(doc.root, "form").expect("form");
        let inputs = doc.find_all_tags(form, "input");
        doc.set_control_value(inputs[0], String::from("bob"));
        let data = doc.collect_form_data(form);
        assert_eq!(
            data,
            vec![
                (String::from("user"), String::from("bob")),
                (String::from("ok"), String::from("on")),
                (String::from("lang"), String::from("tr")),
            ]
        );

        let ed = doc.find_first_tag(doc.root, "div").expect("editor");
        assert!(doc.is_content_editable(ed));
        let (r1, _, _) = doc.edit_insert_text(DomRange::collapsed(ed, 2), "!");
        assert_eq!(doc.text_content(ed), "Hi!");
        let (r2, _, _) = doc.edit_delete_backward(r1);
        assert_eq!(doc.text_content(ed), "Hi");
        assert_eq!(r2.start_offset, 2);
    }
}
