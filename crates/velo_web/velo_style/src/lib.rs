//! `velo-style` — Compact CSS Syntax L3, Selectors L4 (with 64-bit ancestor Bloom filter
//! and bucketed rule index), Cascade L5 (`@layer`, origin, `!important`, inheritance),
//! Custom Properties (`var()` with cycle detection), math (`calc`/`min`/`max`/`clamp`),
//! and color parsing.

pub mod cascade;
pub mod selector;
pub mod syntax;
mod user_agent;
pub mod values;

pub use cascade::{
    BoxProps, ComputedStyle, Display, InheritedProps, MediaContext, OriginStylesheet, Position,
    StyleOrigin, StyleResolver, StyleTree, evaluate_media_query, evaluate_supports_query,
};
pub use selector::{
    AncestorBloom, AttrOp, Combinator, CompoundSelector, ElementState, IndexKey, NthFormula,
    PseudoClass, PseudoElement, RuleIndex, Selector, ShadowContext, SimpleSelector, Specificity,
    matches_selector, parse_selector, parse_selector_list,
};
pub use syntax::{
    CssToken, Declaration, FontFaceRule, Rule, StyleRule, Stylesheet, parse_declaration_list,
    parse_stylesheet, tokenize,
};
pub use user_agent::user_agent_stylesheet;
pub use values::{
    LengthContext, Rgba, VarError, eval_length_px, parse_color, resolve_var_expression,
    split_value_tokens,
};

/// Computes cascaded styles for an entire `Document` from author stylesheets.
#[must_use]
pub fn compute_styles<S: std::hash::BuildHasher>(
    doc: &velo_dom::Document,
    sheets: &[OriginStylesheet],
    media: MediaContext,
    states: &std::collections::HashMap<velo_dom::NodeId, ElementState, S>,
) -> StyleTree {
    StyleResolver::new(sheets, media).resolve_document(doc, states)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;
    use velo_dom::parse_html;

    fn author_sheet(css: &str) -> OriginStylesheet {
        OriginStylesheet {
            origin: StyleOrigin::Author,
            sheet: parse_stylesheet(css),
        }
    }

    #[test]
    fn tokenizer_produces_css_syntax_l3_tokens() {
        let toks = tokenize("/* c */ @media (min-width: 768px) { #app.dark { width: 50%; } }");
        assert!(toks.contains(&CssToken::AtKeyword(String::from("media"))));
        assert!(toks.contains(&CssToken::Dimension(768.0, String::from("px"))));
        assert!(toks.contains(&CssToken::Hash(String::from("app"))));
        assert!(toks.contains(&CssToken::Percentage(50.0)));
    }

    #[test]
    fn parser_recovers_from_malformed_rules_and_unknown_at_rules() {
        let sheet = parse_stylesheet(
            r#"
            @unknown-feature { foo { bar: 1; } }
            broken-declaration-without-block;
            @font-face { font-family: "Geist"; src: url("/geist.woff2"); }
            .valid { color: #ff0000; bad-decl-no-colon; font-weight: bold; }
            "#,
        );
        assert_eq!(sheet.rules.len(), 2);
        assert!(matches!(&sheet.rules[0], Rule::FontFace(ff) if ff.descriptors.len() == 2));
        assert!(matches!(&sheet.rules[1], Rule::Style(sr) if sr.declarations.len() == 2));
    }

    #[test]
    fn specificity_handles_ids_classes_tags_where_is_not_and_pseudo_elements() {
        let id = parse_selector("#hero").expect("id");
        let cls = parse_selector(".card.active").expect("cls");
        let where_sel = parse_selector(":where(#hero, .card) p").expect("where");
        let is_sel = parse_selector(":is(#hero, .card) p").expect("is");
        let not_sel = parse_selector("div:not(#x)").expect("not");
        let before = parse_selector("p::before").expect("before");

        assert_eq!(id.specificity, Specificity(1, 0, 0));
        assert_eq!(cls.specificity, Specificity(0, 2, 0));
        assert_eq!(where_sel.specificity, Specificity(0, 0, 1));
        assert_eq!(is_sel.specificity, Specificity(1, 0, 1));
        assert_eq!(not_sel.specificity, Specificity(1, 0, 1));
        assert_eq!(before.specificity, Specificity(0, 0, 2));
    }

    #[test]
    fn common_state_and_position_pseudo_classes_match() {
        let parsed = parse_html(
            "<ul><li>1<li>2<li>3</ul><a href='/x'>link</a><a>plain</a>\
             <input type=checkbox checked><input type=text disabled><button>ok</button>",
        );
        let doc = &parsed.document;
        let count = |raw: &str| {
            let selector = parse_selector(raw).expect(raw);
            let states = std::collections::HashMap::<_, ElementState>::new();
            ["html", "li", "a", "input", "button"]
                .iter()
                .flat_map(|tag| doc.find_all_tags(doc.root, tag))
                .filter(|&node| {
                    matches_selector(
                        doc,
                        node,
                        &selector,
                        AncestorBloom::empty(),
                        &states,
                        ShadowContext::default(),
                    )
                })
                .count()
        };
        for (selector, expected) in [
            (":root", 1),
            ("a:link", 1),
            ("a:any-link:not(:visited)", 1),
            ("a:visited", 0),
            ("input:checked", 1),
            ("input:disabled", 1),
            ("input:enabled", 1),
            ("button:enabled", 1),
            ("li:nth-last-child(1)", 1),
            ("li:nth-of-type(odd)", 2),
            ("a:first-of-type", 1),
            ("a:last-of-type", 1),
            ("li:only-child", 0),
        ] {
            assert_eq!(count(selector), expected, "{selector}");
        }
    }

    #[test]
    fn bloom_filter_rejects_missing_ancestors_without_false_negatives() {
        let parsed = parse_html(
            "<main id=\"app\"><section class=\"feed\"><article><p>hi</p></article></section></main>",
        );
        let doc = &parsed.document;
        let main = doc.find_first_tag(doc.root, "main").expect("main");
        let section = doc.find_first_tag(doc.root, "section").expect("section");
        let article = doc.find_first_tag(doc.root, "article").expect("article");
        let p = doc.find_first_tag(doc.root, "p").expect("p");

        let bloom = AncestorBloom::empty()
            .with_element(doc, main)
            .with_element(doc, section)
            .with_element(doc, article);

        let matching = parse_selector("#app .feed p").expect("matching");
        let missing = parse_selector("#sidebar .feed p").expect("missing");

        assert_ne!(matching.ancestor_bloom_mask, 0);
        assert!(bloom.might_contain_all(matching.ancestor_bloom_mask));
        assert!(!bloom.might_contain_all(missing.ancestor_bloom_mask));

        let states = HashMap::new();
        assert!(matches_selector(
            doc,
            p,
            &matching,
            bloom,
            &states,
            ShadowContext::default()
        ));
        assert!(!matches_selector(
            doc,
            p,
            &missing,
            bloom,
            &states,
            ShadowContext::default()
        ));
    }

    #[test]
    fn selectors_match_combinators_pseudos_nth_child_and_attributes() {
        let parsed = parse_html(
            "<div id=\"list\"><span data-role=\"Primary-Btn\" class=\"btn\">1</span><span data-role=\"secondary\" class=\"btn\">2</span><span class=\"empty\"></span></div>",
        );
        let doc = &parsed.document;
        let spans = doc.find_all_tags(doc.root, "span");
        let mut states = HashMap::new();
        states.insert(
            spans[1],
            ElementState {
                hover: true,
                focus: true,
                active: false,
            },
        );

        let s_attr_ci = parse_selector("span[data-role^=\"primary\" i]").expect("attr ci");
        let s_next_sib = parse_selector("span:first-child + span:hover:focus").expect("next sib");
        let s_nth_even = parse_selector("span:nth-child(even)").expect("even");
        let s_nth_odd = parse_selector("span:nth-child(2n+1)").expect("odd");
        let s_not = parse_selector("span:not(.empty)").expect("not");
        let s_empty = parse_selector("span:empty:last-child").expect("empty");
        let s_is = parse_selector(":is(#list) > span:nth-child(2)").expect("is");

        let div = doc.find_first_tag(doc.root, "div").expect("div");
        let bloom = AncestorBloom::empty().with_element(doc, div);

        assert!(matches_selector(
            doc,
            spans[0],
            &s_attr_ci,
            bloom,
            &states,
            ShadowContext::default()
        ));
        assert!(!matches_selector(
            doc,
            spans[1],
            &s_attr_ci,
            bloom,
            &states,
            ShadowContext::default()
        ));
        assert!(matches_selector(
            doc,
            spans[1],
            &s_next_sib,
            bloom,
            &states,
            ShadowContext::default()
        ));
        assert!(matches_selector(
            doc,
            spans[1],
            &s_nth_even,
            bloom,
            &states,
            ShadowContext::default()
        ));
        assert!(matches_selector(
            doc,
            spans[0],
            &s_nth_odd,
            bloom,
            &states,
            ShadowContext::default()
        ));
        assert!(matches_selector(
            doc,
            spans[2],
            &s_nth_odd,
            bloom,
            &states,
            ShadowContext::default()
        ));
        assert!(matches_selector(
            doc,
            spans[0],
            &s_not,
            bloom,
            &states,
            ShadowContext::default()
        ));
        assert!(!matches_selector(
            doc,
            spans[2],
            &s_not,
            bloom,
            &states,
            ShadowContext::default()
        ));
        assert!(matches_selector(
            doc,
            spans[2],
            &s_empty,
            bloom,
            &states,
            ShadowContext::default()
        ));
        assert!(matches_selector(
            doc,
            spans[1],
            &s_is,
            bloom,
            &states,
            ShadowContext::default()
        ));
    }

    #[test]
    fn shadow_host_and_slotted_structural_hooks_respect_shadow_context() {
        let parsed = parse_html("<div class=\"card\"></div>");
        let doc = &parsed.document;
        let div = doc.find_first_tag(doc.root, "div").expect("div");
        let host_sel = parse_selector(":host(.card)").expect("host");
        let slotted_sel = parse_selector("::slotted(.card)").expect("slotted");
        let states = HashMap::new();

        assert!(!matches_selector(
            doc,
            div,
            &host_sel,
            AncestorBloom::empty(),
            &states,
            ShadowContext::default()
        ));
        assert!(matches_selector(
            doc,
            div,
            &host_sel,
            AncestorBloom::empty(),
            &states,
            ShadowContext {
                is_shadow_host: true,
                is_slotted: false
            }
        ));
        assert!(matches_selector(
            doc,
            div,
            &slotted_sel,
            AncestorBloom::empty(),
            &states,
            ShadowContext {
                is_shadow_host: false,
                is_slotted: true
            }
        ));
    }

    #[test]
    fn cascade_layer_normal_and_important_inversion_follows_cascade_l5() {
        let parsed = parse_html("<p id=\"p1\">text</p>");
        let doc = &parsed.document;
        let p = doc.find_first_tag(doc.root, "p").expect("p");

        // Normal: unlayered > theme > base (even though #p1 in base has higher specificity!)
        // !important: base !important > theme !important > unlayered !important
        let css = r"
            @layer base, theme;
            @layer base {
                #p1 { color: red; background-color: blue !important; }
            }
            @layer theme {
                p { color: green; background-color: yellow !important; }
            }
            p { color: white; background-color: black !important; }
        ";
        let tree = compute_styles(
            doc,
            &[author_sheet(css)],
            MediaContext::default(),
            &HashMap::new(),
        );
        let style = tree.get(p).expect("p style");

        assert_eq!(style.inherited.color, Rgba::WHITE);
        assert_eq!(style.box_props.background_color, Rgba::new(0, 0, 255, 255));
    }

    #[test]
    fn cascade_origin_precedence_and_important_origin_inversion() {
        let parsed = parse_html("<p>hello</p>");
        let doc = &parsed.document;
        let p = doc.find_first_tag(doc.root, "p").expect("p");

        let ua = OriginStylesheet {
            origin: StyleOrigin::UserAgent,
            sheet: parse_stylesheet("p { color: black; opacity: 0.5 !important; }"),
        };
        let author = OriginStylesheet {
            origin: StyleOrigin::Author,
            sheet: parse_stylesheet("p { color: blue; opacity: 1.0 !important; }"),
        };
        let tree = compute_styles(doc, &[ua, author], MediaContext::default(), &HashMap::new());
        let style = tree.get(p).expect("p style");

        // Author beats UA for normal; UA !important beats Author !important
        assert_eq!(style.inherited.color, Rgba::new(0, 0, 255, 255));
        assert!((style.box_props.opacity - 0.5).abs() < 0.001);
    }

    #[test]
    fn inherit_initial_unset_and_cow_arc_sharing_work() {
        let parsed = parse_html(
            "<div id=\"parent\"><span id=\"same\">a</span><span id=\"reset\">b</span><span id=\"inhbg\">c</span></div>",
        );
        let doc = &parsed.document;
        let parent = doc.find_first_tag(doc.root, "div").expect("div");
        let spans = doc.find_all_tags(doc.root, "span");

        let css = r"
            #parent { color: red; background-color: #112233; font-size: 20px; }
            #reset { color: initial; background-color: unset; }
            #inhbg { background-color: inherit; }
        ";
        let tree = compute_styles(
            doc,
            &[author_sheet(css)],
            MediaContext::default(),
            &HashMap::new(),
        );

        let s_parent = tree.get(parent).expect("parent");
        let s_same = tree.get(spans[0]).expect("same");
        let s_reset = tree.get(spans[1]).expect("reset");
        let s_inhbg = tree.get(spans[2]).expect("inhbg");

        // Copy-on-Write: child with no inherited overrides shares parent's Arc pointer
        assert!(Arc::ptr_eq(&s_parent.inherited, &s_same.inherited));
        assert_eq!(s_same.inherited.color, Rgba::new(255, 0, 0, 255));
        assert_eq!(s_reset.inherited.color, Rgba::BLACK);
        assert_eq!(s_reset.box_props.background_color, Rgba::TRANSPARENT);
        assert_eq!(
            s_inhbg.box_props.background_color,
            Rgba::new(0x11, 0x22, 0x33, 255)
        );
    }

    #[test]
    fn custom_properties_fallback_and_cycle_detection() {
        let mut props = HashMap::new();
        props.insert(String::from("--gap"), String::from("12px"));
        props.insert(String::from("--a"), String::from("var(--b)"));
        props.insert(String::from("--b"), String::from("var(--a)"));
        props.insert(String::from("--self"), String::from("var(--self, 10px)"));

        assert_eq!(
            resolve_var_expression("calc(var(--gap) * 2)", &props),
            Ok(String::from("calc(12px * 2)"))
        );
        assert_eq!(
            resolve_var_expression("var(--missing, var(--gap))", &props),
            Ok(String::from("12px"))
        );
        assert_eq!(
            resolve_var_expression("var(--a, 99px)", &props),
            Err(VarError::Cycle)
        );
        assert_eq!(
            resolve_var_expression("var(--self)", &props),
            Err(VarError::Cycle)
        );

        // End-to-end in Cascade: cyclic var() falls back to guaranteed-invalid (`unset`)
        let parsed = parse_html("<div id=\"outer\"><p id=\"inner\">x</p></div>");
        let doc = &parsed.document;
        let inner = doc.find_first_tag(doc.root, "p").expect("p");
        let css = r"
            #outer { color: lime; --c1: var(--c2); --c2: var(--c1); }
            #inner { color: var(--c1, red); width: calc(var(--w, 40px) + 10px); }
        ";
        let tree = compute_styles(
            doc,
            &[author_sheet(css)],
            MediaContext::default(),
            &HashMap::new(),
        );
        let style = tree.get(inner).expect("inner");
        // Cyclic `color: var(--c1, red)` becomes `unset` -> inherits `lime` from `#outer`!
        assert_eq!(style.inherited.color, Rgba::new(0, 255, 0, 255));
        assert_eq!(style.box_props.width, Some(50.0));
    }

    #[test]
    fn calc_min_max_clamp_and_units_evaluate_accurately() {
        let ctx = LengthContext {
            font_size_px: 20.0,
            root_font_size_px: 16.0,
            viewport_width: 1000.0,
            viewport_height: 800.0,
            percent_base: 500.0,
        };
        assert_eq!(eval_length_px("calc(10px + 2 * 5px)", ctx), Some(20.0));
        assert_eq!(eval_length_px("calc((100% - 100px) / 2)", ctx), Some(200.0));
        assert_eq!(eval_length_px("calc(2rem + 1em + 10vw)", ctx), Some(152.0));
        assert_eq!(eval_length_px("min(300px, 50%)", ctx), Some(250.0));
        assert_eq!(eval_length_px("max(100px, 20vh)", ctx), Some(160.0));
        assert_eq!(
            eval_length_px("clamp(100px, 50vw, 400px)", ctx),
            Some(400.0)
        );
        assert_eq!(eval_length_px("clamp(100px, 5vw, 400px)", ctx), Some(100.0));
        assert_eq!(eval_length_px("calc(10px / 0)", ctx), None);
    }

    #[test]
    fn color_parser_supports_hex_rgb_rgba_hsl_and_keywords() {
        assert_eq!(parse_color("#0f8", None), Some(Rgba::new(0, 255, 136, 255)));
        assert_eq!(
            parse_color("#0f88", None),
            Some(Rgba::new(0, 255, 136, 136))
        );
        assert_eq!(
            parse_color("#123456", None),
            Some(Rgba::new(0x12, 0x34, 0x56, 255))
        );
        assert_eq!(
            parse_color("#12345680", None),
            Some(Rgba::new(0x12, 0x34, 0x56, 0x80))
        );
        assert_eq!(
            parse_color("rgb(255, 128, 0)", None),
            Some(Rgba::new(255, 128, 0, 255))
        );
        assert_eq!(
            parse_color("rgb(255 0 128 / 50%)", None),
            Some(Rgba::new(255, 0, 128, 128))
        );
        assert_eq!(
            parse_color("rgba(10, 20, 30, 0.5)", None),
            Some(Rgba::new(10, 20, 30, 128))
        );
        assert_eq!(
            parse_color("hsl(120deg, 100%, 50%)", None),
            Some(Rgba::new(0, 255, 0, 255))
        );
        assert_eq!(parse_color("transparent", None), Some(Rgba::TRANSPARENT));
        assert_eq!(
            parse_color("currentColor", Some(Rgba::WHITE)),
            Some(Rgba::WHITE)
        );
        assert_eq!(
            parse_color("rebeccapurple", None),
            Some(Rgba::new(102, 51, 153, 255))
        );
    }

    #[test]
    fn media_supports_and_pseudo_element_styles_resolve() {
        let parsed = parse_html("<div class=\"box\">hi</div>");
        let doc = &parsed.document;
        let div = doc.find_first_tag(doc.root, "div").expect("div");

        let css = r#"
            @media screen and (min-width: 800px) and (prefers-color-scheme: dark) {
                @supports (display: grid) {
                    .box { display: grid; width: 640px; }
                    .box::before { content: ">"; color: cyan; }
                }
            }
        "#;
        let media = MediaContext {
            viewport_width: 1280.0,
            viewport_height: 720.0,
            prefers_dark: true,
        };
        let tree = compute_styles(doc, &[author_sheet(css)], media, &HashMap::new());
        let style = tree.get(div).expect("div style");
        assert_eq!(style.box_props.display, Display::Grid);
        assert_eq!(style.box_props.width, Some(640.0));
        let before = style.before.as_ref().expect("::before style");
        assert_eq!(before.inherited.color, Rgba::new(0, 255, 255, 255));
        assert_eq!(before.get_property("content"), Some("\">\""));
    }

    #[test]
    fn shadow_dom_scopes_styles_and_matches_host_and_slotted() {
        let html = r#"
            <div id="host" class="active">
                <template shadowrootmode="open">
                    <style>
                        :host { display: block; width: 300px; }
                        :host(.active) { background-color: #112233; }
                        .inner { color: #00ff00; }
                        ::slotted(.item) { color: #ff0088; }
                    </style>
                    <p class="inner">Shadow text</p>
                    <slot></slot>
                </template>
                <span class="item">Slotted</span>
            </div>
            <p class="inner" id="outside">Outside</p>
        "#;
        let parsed = parse_html(html);
        let doc = &parsed.document;
        let outer_css = ".inner { color: #0000ff; }";
        let tree = compute_styles(
            doc,
            &[author_sheet(outer_css)],
            MediaContext::default(),
            &HashMap::new(),
        );

        let host = doc.find_first_tag(doc.root, "div").expect("host");
        let sr = doc.shadow_root(host).expect("shadow root");
        let shadow_p = doc.find_first_tag(sr, "p").expect("shadow p");
        let outside_p = doc.find_first_tag(doc.root, "p").expect("outside p");
        let slotted_span = doc.find_first_tag(host, "span").expect("slotted span");

        // `:host` + `:host(.active)` styled the shadow host
        let host_style = tree.get(host).expect("host style");
        assert_eq!(host_style.box_props.display, Display::Block);
        assert_eq!(host_style.box_props.width, Some(300.0));
        assert_eq!(
            host_style.box_props.background_color,
            Rgba::new(0x11, 0x22, 0x33, 255)
        );

        // Shadow `.inner` got green from shadow `<style>`, NOT blue from outer CSS
        assert_eq!(
            tree.get(shadow_p).expect("shadow p").inherited.color,
            Rgba::new(0, 255, 0, 255)
        );
        // Outside `.inner` got blue from outer CSS, NOT green leaked from shadow `<style>`
        assert_eq!(
            tree.get(outside_p).expect("outside p").inherited.color,
            Rgba::new(0, 0, 255, 255)
        );
        // Slotted `.item` got pink `#ff0088` via `::slotted(.item)`
        assert_eq!(
            tree.get(slotted_span)
                .expect("slotted span")
                .inherited
                .color,
            Rgba::new(255, 0, 0x88, 255)
        );
    }
}
