//! `velo-layout` — Flat-Tree Box Generation, BFC/IFC, Floats/Clear, Flexbox, CSS Grid,
//! Table Layout, Positioning (`relative`/`absolute`/`fixed`/`sticky`), Stacking Contexts,
//! Windows DirectWrite Shaping, and Hit-Testing (`elementFromPoint`, `getBoundingClientRect`).

pub mod box_tree;
pub mod flow;
pub mod hit_test;
mod inline;
pub mod text;

pub use box_tree::{
    AlignItems, BoxId, BoxKind, BoxSizing, ClearSide, DisplayMode, EdgeSizes, FlexDirection,
    FlexWrap, FloatSide, GridPlacement, JustifyContent, LayoutBox, LayoutStyle, LayoutTree,
    OverflowMode, PercentSizes, Rect, TextAlign, TrackSize, build_box_tree,
    build_box_tree_with_images, parse_track_list,
};
pub use flow::{collapse_margins, run_layout};
pub use hit_test::{
    compute_intersection_ratio, element_from_point, establishes_stacking_context,
    get_bounding_client_rect, hit_test,
};
pub use text::{
    DeterministicTextShaper, DirectWriteShaper, FontFamily, FontSpec, LineSegment, TextMetrics,
    TextOverflow, TextShaper, WhiteSpace, create_text_layout, layout_inline_text,
};

use std::collections::HashMap;
use velo_dom::{Document, NodeId};
use velo_style::StyleTree;

/// Builds the layout box tree and runs full layout using Windows DirectWrite shaping
/// (with automatic deterministic fallback if unavailable).
#[must_use]
pub fn compute_layout(
    doc: &Document,
    styles: &StyleTree,
    viewport_width: f32,
    viewport_height: f32,
) -> LayoutTree {
    let shaper = DirectWriteShaper::default();
    compute_layout_with_shaper(
        doc,
        styles,
        viewport_width,
        viewport_height,
        0.0,
        0.0,
        &shaper,
    )
}

/// Runs full layout with an explicit `TextShaper` and scroll offset `(scroll_x, scroll_y)`.
#[must_use]
pub fn compute_layout_with_shaper(
    doc: &Document,
    styles: &StyleTree,
    viewport_width: f32,
    viewport_height: f32,
    scroll_x: f32,
    scroll_y: f32,
    shaper: &dyn TextShaper,
) -> LayoutTree {
    compute_layout_with_images(
        doc,
        styles,
        Rect::new(0.0, 0.0, viewport_width, viewport_height),
        (scroll_x, scroll_y),
        shaper,
        &HashMap::new(),
    )
}

/// Runs full layout, sizing `<img>` boxes from their decoded pixel dimensions.
#[must_use]
pub fn compute_layout_with_images<S: std::hash::BuildHasher>(
    doc: &Document,
    styles: &StyleTree,
    viewport: Rect,
    (scroll_x, scroll_y): (f32, f32),
    shaper: &dyn TextShaper,
    images: &HashMap<NodeId, (f32, f32), S>,
) -> LayoutTree {
    let mut tree = build_box_tree_with_images(doc, styles, viewport, scroll_x, scroll_y, images);
    run_layout(&mut tree, shaper);
    tree
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use velo_dom::parse_html;
    use velo_style::{
        MediaContext, OriginStylesheet, StyleOrigin, compute_styles, parse_stylesheet,
    };

    fn layout_html(html: &str, css: &str, vw: f32, vh: f32) -> (Document, LayoutTree) {
        layout_html_scrolled(html, css, vw, vh, 0.0, 0.0)
    }

    fn layout_html_scrolled(
        html: &str,
        css: &str,
        vw: f32,
        vh: f32,
        scroll_x: f32,
        scroll_y: f32,
    ) -> (Document, LayoutTree) {
        let parsed = parse_html(html);
        let sheet = OriginStylesheet {
            origin: StyleOrigin::Author,
            sheet: parse_stylesheet(css),
        };
        let media = MediaContext {
            viewport_width: vw,
            viewport_height: vh,
            prefers_dark: false,
        };
        let styles = compute_styles(&parsed.document, &[sheet], media, &HashMap::new());
        let tree = compute_layout_with_shaper(
            &parsed.document,
            &styles,
            vw,
            vh,
            scroll_x,
            scroll_y,
            &DeterministicTextShaper,
        );
        (parsed.document, tree)
    }

    fn find_by_id(doc: &Document, id_attr: &str) -> NodeId {
        for rec in &doc.nodes {
            if doc.get_attribute(rec.id, "id") == Some(id_attr) {
                return rec.id;
            }
        }
        panic!("missing element #{id_attr}");
    }

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.5
    }

    #[test]
    fn display_none_excluded_and_display_contents_promotes_children() {
        let (doc, tree) = layout_html(
            "<div id=\"gone\">hidden</div><div id=\"wrap\"><p id=\"kept\"></p></div>",
            "#gone { display: none; } #wrap { display: contents; } #kept { height: 40px; }",
            800.0,
            600.0,
        );
        assert!(tree.box_for_node(find_by_id(&doc, "gone")).is_none());
        assert!(tree.box_for_node(find_by_id(&doc, "wrap")).is_none());
        let kept = tree
            .box_for_node(find_by_id(&doc, "kept"))
            .expect("promoted child");
        assert!(approx(kept.border_box.height, 40.0));
        assert!(approx(kept.border_box.y, 0.0));
    }

    #[test]
    fn bfc_margin_collapsing_box_sizing_and_aspect_ratio() {
        let (doc, tree) = layout_html(
            "<div id=\"a\"></div><div id=\"b\"></div><div id=\"c\"></div>",
            r"
            #a { width: 200px; height: 50px; padding: 10px; border: 5px solid black; box-sizing: border-box; margin-bottom: 30px; }
            #b { width: 200px; height: 40px; margin-top: 20px; box-sizing: content-box; padding: 10px; }
            #c { width: 160px; aspect-ratio: 16 / 9; }
            ",
            800.0,
            600.0,
        );
        let a = tree.box_for_node(find_by_id(&doc, "a")).expect("a");
        let b = tree.box_for_node(find_by_id(&doc, "b")).expect("b");
        let c = tree.box_for_node(find_by_id(&doc, "c")).expect("c");

        // border-box: border_box == 200x50, content_box == 170x20
        assert!(approx(a.border_box.width, 200.0));
        assert!(approx(a.border_box.height, 50.0));
        assert!(approx(a.content_box.width, 170.0));
        assert!(approx(a.content_box.height, 20.0));

        // margin collapsing: max(30, 20) == 30 -> b.y == 50 + 30 == 80
        assert!(approx(b.border_box.y, 80.0));
        // content-box: border_box == 220x60
        assert!(approx(b.border_box.width, 220.0));
        assert!(approx(b.border_box.height, 60.0));

        // aspect-ratio 16/9 on width 160 -> height 90
        assert!(approx(c.border_box.height, 90.0));
    }

    #[test]
    fn bfc_floats_and_clear_both() {
        let (doc, tree) = layout_html(
            "<div id=\"l\"></div><div id=\"r\"></div><div id=\"after\"></div>",
            r"
            #l { float: left; width: 100px; height: 60px; }
            #r { float: right; width: 120px; height: 90px; }
            #after { clear: both; height: 20px; }
            ",
            500.0,
            400.0,
        );
        let l = tree.box_for_node(find_by_id(&doc, "l")).expect("l");
        let r = tree.box_for_node(find_by_id(&doc, "r")).expect("r");
        let after = tree.box_for_node(find_by_id(&doc, "after")).expect("after");

        assert!(approx(l.border_box.x, 0.0));
        assert!(approx(r.border_box.x, 380.0));
        // Cleared below tallest float (90px)
        assert!(approx(after.border_box.y, 90.0));
    }

    #[test]
    fn ifc_line_wrapping_and_ellipsis_truncation() {
        let (doc, tree) = layout_html(
            "<p id=\"wrap\">hello world from velo layout engine</p><p id=\"ell\">very long single line heading text</p>",
            r"
            #wrap { width: 90px; font-size: 16px; }
            #ell { width: 80px; font-size: 16px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
            ",
            400.0,
            300.0,
        );
        let wrap = tree.box_for_node(find_by_id(&doc, "wrap")).expect("wrap");
        let wrap_text = tree.get(wrap.children[0]);
        assert!(wrap_text.text_lines.len() >= 2);

        let ell = tree.box_for_node(find_by_id(&doc, "ell")).expect("ell");
        let ell_text = tree.get(ell.children[0]);
        assert_eq!(ell_text.text_lines.len(), 1);
        assert!(ell_text.text_lines[0].ellipsized);
        assert!(ell_text.text_lines[0].text.ends_with("..."));
        assert!(ell_text.text_lines[0].width <= 80.5);
    }

    #[test]
    fn flexbox_grow_gap_order_justify_align_and_wrap() {
        let (doc, tree) = layout_html(
            "<div id=\"row\"><div id=\"i1\"></div><div id=\"i2\"></div><div id=\"i3\"></div></div><div id=\"wraprow\"><div id=\"w1\"></div><div id=\"w2\"></div><div id=\"w3\"></div></div>",
            r"
            #row { display: flex; width: 420px; height: 100px; gap: 10px; align-items: center; }
            #i1 { flex-grow: 1; flex-basis: 0px; height: 40px; order: 2; }
            #i2 { flex-grow: 2; flex-basis: 0px; height: 20px; order: 1; }
            #i3 { width: 100px; height: 60px; order: 3; }
            #wraprow { display: flex; flex-wrap: wrap; width: 200px; gap: 10px; }
            #w1, #w2, #w3 { width: 90px; height: 30px; }
            ",
            600.0,
            400.0,
        );
        let i1 = tree.box_for_node(find_by_id(&doc, "i1")).expect("i1");
        let i2 = tree.box_for_node(find_by_id(&doc, "i2")).expect("i2");
        let i3 = tree.box_for_node(find_by_id(&doc, "i3")).expect("i3");

        // Free space = 420 - 20(gaps) - 100(i3) = 300 -> i2(grow 2) = 200px, i1(grow 1) = 100px
        // Order: i2 (x=0..200), gap 10, i1 (x=210..310), gap 10, i3 (x=320..420)
        assert!(approx(i2.border_box.x, 0.0));
        assert!(approx(i2.border_box.width, 200.0));
        assert!(approx(i2.border_box.y, 40.0)); // centered in 100px container
        assert!(approx(i1.border_box.x, 210.0));
        assert!(approx(i1.border_box.width, 100.0));
        assert!(approx(i1.border_box.y, 30.0));
        assert!(approx(i3.border_box.x, 320.0));
        assert!(approx(i3.border_box.width, 100.0));

        // Wrap row: w1 (0,0), w2 (100,0), w3 wraps to row 2 (0, 40)
        let w1 = tree.box_for_node(find_by_id(&doc, "w1")).expect("w1");
        let w2 = tree.box_for_node(find_by_id(&doc, "w2")).expect("w2");
        let w3 = tree.box_for_node(find_by_id(&doc, "w3")).expect("w3");
        assert!(approx(w1.border_box.x, 0.0));
        assert!(approx(w2.border_box.x, 100.0));
        assert!(approx(w3.border_box.x, 0.0));
        assert!(w3.border_box.y > w1.border_box.y);
    }

    #[test]
    fn a_growing_column_item_keeps_its_content_height() {
        let page = "<div id=\"page\"><div id=\"main\"><div id=\"tall\"></div></div>\
                    <div id=\"foot\"></div></div>";
        let css = |content: u32| {
            format!(
                "#page {{ display: flex; flex-direction: column; min-height: 400px; }}
                 #main {{ flex: 1; }} #tall {{ height: {content}px; }} #foot {{ height: 50px; }}"
            )
        };
        let foot_y = |content: u32| {
            let (doc, tree) = layout_html(page, &css(content), 600.0, 400.0);
            let main = tree.box_for_node(find_by_id(&doc, "main")).expect("main");
            let foot = tree.box_for_node(find_by_id(&doc, "foot")).expect("foot");
            assert!(approx(main.border_box.bottom(), foot.border_box.y));
            foot.border_box.y
        };
        // Long content pushes the footer down; short content leaves it at the bottom edge.
        assert!(approx(foot_y(900), 900.0));
        assert!(approx(foot_y(100), 350.0));
    }

    #[test]
    fn grid_items_may_name_columns_past_the_template() {
        let (doc, tree) = layout_html(
            "<div id=\"grid\"><div id=\"a\"></div><div id=\"b\"></div></div>",
            "#grid { display: grid; width: 300px; grid-template-columns: 100px 100px; }
             #a { grid-column: 4; grid-row: 1; height: 10px; }
             #b { grid-column: 999999; grid-row: 999999; height: 10px; }",
            600.0,
            400.0,
        );
        let a = tree.box_for_node(find_by_id(&doc, "a")).expect("a");
        assert!(a.border_box.x >= 200.0);
        assert!(tree.box_for_node(find_by_id(&doc, "b")).is_some());
    }

    #[test]
    fn grid_template_shorthand_places_areas_and_sizes_columns() {
        let (doc, tree) = layout_html(
            "<div id=\"grid\"><div id=\"side\"></div><div id=\"body\"><div id=\"box\"></div></div>\
             <div id=\"foot\"></div></div>\
             <div id=\"cards\"><div id=\"c1\"></div><div id=\"c2\"></div><div id=\"c3\"></div></div>",
            "#grid { display: grid; width: 600px; column-gap: 20px;
                     grid-template: min-content 1fr / 100px minmax(0, 1fr) min-content;
                     grid-template-areas: 'side body tools' 'foot foot foot'; }
             #side { grid-area: side; height: 10px; } #body { grid-area: body; }
             #box { height: 300px; } #foot { grid-area: 2 / 1 / 3 / -1; height: 30px; }
             #cards { display: grid; width: 600px;
                      grid-template-columns: repeat(auto-fill, minmax(200px, 1fr)); }
             #c1, #c2, #c3 { height: 10px; }",
            600.0,
            400.0,
        );
        let rect = |id: &str| {
            tree.box_for_node(find_by_id(&doc, id))
                .expect(id)
                .border_box
        };
        assert!(approx(rect("body").x, 120.0));
        assert!(approx(rect("body").width, 460.0));
        assert!(approx(rect("foot").y, 300.0));
        assert!(approx(rect("foot").width, 600.0));
        assert!(approx(rect("c3").x, 400.0));
        assert!(approx(rect("c3").y, rect("c1").y));
    }

    #[test]
    fn css_grid_fr_minmax_repeat_gap_and_template_areas() {
        let (doc, tree) = layout_html(
            "<div id=\"grid\"><div id=\"hdr\"></div><div id=\"nav\"></div><div id=\"main\"></div></div>",
            r#"
            #grid {
                display: grid;
                width: 420px;
                grid-template-columns: 100px repeat(2, minmax(50px, 1fr));
                grid-template-rows: 40px 120px;
                grid-template-areas:
                    "header header header"
                    "nav main main";
                gap: 10px;
            }
            #hdr { grid-area: header; }
            #nav { grid-area: nav; }
            #main { grid-area: main; }
            "#,
            600.0,
            400.0,
        );
        let hdr = tree.box_for_node(find_by_id(&doc, "hdr")).expect("hdr");
        let nav = tree.box_for_node(find_by_id(&doc, "nav")).expect("nav");
        let main = tree.box_for_node(find_by_id(&doc, "main")).expect("main");

        // Available width = 420 - 20(2 col gaps) = 400 -> col0=100, col1=150, col2=150
        assert!(approx(hdr.border_box.x, 0.0));
        assert!(approx(hdr.border_box.width, 420.0));
        assert!(approx(hdr.border_box.height, 40.0));

        assert!(approx(nav.border_box.x, 0.0));
        assert!(approx(nav.border_box.y, 50.0)); // 40 + 10 row-gap
        assert!(approx(nav.border_box.width, 100.0));
        assert!(approx(nav.border_box.height, 120.0));

        assert!(approx(main.border_box.x, 110.0)); // 100 + 10 col-gap
        assert!(approx(main.border_box.y, 50.0));
        assert!(approx(main.border_box.width, 310.0)); // 150 + 10 + 150
    }

    #[test]
    fn table_layout_aligns_columns_and_colspan() {
        let (doc, tree) = layout_html(
            "<table id=\"tbl\"><tr><td id=\"c1\">A</td><td id=\"c2\">B</td></tr><tr><td id=\"c3\" colspan=\"2\">Full</td></tr></table>",
            "#tbl { width: 300px; } td { height: 25px; }",
            600.0,
            400.0,
        );
        let c1 = tree.box_for_node(find_by_id(&doc, "c1")).expect("c1");
        let c2 = tree.box_for_node(find_by_id(&doc, "c2")).expect("c2");
        let c3 = tree.box_for_node(find_by_id(&doc, "c3")).expect("c3");

        assert!(approx(c1.border_box.x, 0.0));
        assert!(approx(c1.border_box.width, 150.0));
        assert!(approx(c2.border_box.x, 150.0));
        assert!(approx(c2.border_box.width, 150.0));
        assert!(approx(c3.border_box.y, 25.0));
        assert!(approx(c3.border_box.width, 300.0));
    }

    #[test]
    fn position_relative_absolute_fixed_and_sticky_clamping() {
        let html = r#"
            <div id="container">
                <div id="rel"></div>
                <div id="abs"></div>
                <div id="sticky"></div>
            </div>
            <div id="fix"></div>
        "#;
        let css = r"
            #container { position: relative; width: 400px; height: 500px; margin-top: 50px; }
            #rel { position: relative; left: 15px; top: 10px; width: 100px; height: 40px; }
            #abs { position: absolute; right: 20px; bottom: 30px; width: 80px; height: 50px; }
            #sticky { position: sticky; top: 10px; width: 100px; height: 40px; }
            #fix { position: fixed; right: 10px; top: 10px; width: 60px; height: 30px; }
        ";
        let (doc, tree) = layout_html_scrolled(html, css, 800.0, 600.0, 0.0, 200.0);

        let rel = tree.box_for_node(find_by_id(&doc, "rel")).expect("rel");
        let abs = tree.box_for_node(find_by_id(&doc, "abs")).expect("abs");
        let sticky = tree
            .box_for_node(find_by_id(&doc, "sticky"))
            .expect("sticky");
        let fix = tree.box_for_node(find_by_id(&doc, "fix")).expect("fix");

        // Relative shifted (+15, +10) from container top (y=50)
        assert!(approx(rel.border_box.x, 15.0));
        assert!(approx(rel.border_box.y, 60.0));

        // Absolute relative to #container (0, 50, 400, 500): right 20 -> x=300, bottom 30 -> y=470
        assert!(approx(abs.border_box.x, 300.0));
        assert!(approx(abs.border_box.y, 470.0));

        // Sticky clamped to scroll_y(200) + top(10) = 210 (still inside container bottom 550)
        assert!(approx(sticky.border_box.y, 210.0));

        // Fixed stays at viewport right(800 - 10 - 60 = 730), top=10 regardless of scroll_y=200
        let fix_rect = get_bounding_client_rect(&tree, find_by_id(&doc, "fix")).expect("fix rect");
        assert!(approx(fix.border_box.x, 730.0));
        assert!(approx(fix_rect.y, 10.0));
    }

    #[test]
    fn hit_test_respects_z_index_overflow_clip_and_pointer_events() {
        let html = r#"
            <div id="low"></div>
            <div id="high"></div>
            <div id="ghost"></div>
            <div id="clipper"><div id="clipped"></div></div>
        "#;
        let css = r"
            #low { position: absolute; left: 0px; top: 0px; width: 100px; height: 100px; z-index: 1; }
            #high { position: absolute; left: 0px; top: 0px; width: 100px; height: 100px; z-index: 10; }
            #ghost { position: absolute; left: 0px; top: 0px; width: 100px; height: 100px; z-index: 20; pointer-events: none; }
            #clipper { position: absolute; left: 200px; top: 0px; width: 50px; height: 50px; overflow: hidden; }
            #clipped { width: 120px; height: 50px; }
        ";
        let (doc, tree) = layout_html(html, css, 600.0, 400.0);
        let high = find_by_id(&doc, "high");
        let clipped = find_by_id(&doc, "clipped");

        // At (50, 50): #ghost has pointer-events:none, so #high (z=10) wins over #low (z=1)
        assert_eq!(element_from_point(&tree, 50.0, 50.0), Some(high));

        // Inside #clipper (220, 20): hits #clipped
        assert_eq!(hit_test(&tree, 220.0, 20.0), Some(clipped));

        // Outside #clipper right edge (280, 20): #clipped is clipped away -> does NOT hit #clipped
        assert_ne!(hit_test(&tree, 280.0, 20.0), Some(clipped));

        let high_rect = get_bounding_client_rect(&tree, high).expect("rect");
        assert_eq!(high_rect, Rect::new(0.0, 0.0, 100.0, 100.0));
    }

    #[test]
    fn directwrite_shaper_measures_turkish_and_emoji_text() {
        let dw = DirectWriteShaper::default();
        let tr = dw.measure("Türkçe ışık ğüşıöç", 16.0, 400);
        let emoji = dw.measure("🚀🔥", 16.0, 400);
        assert!(tr.width > 50.0);
        assert!(tr.height >= 16.0);
        assert!(emoji.width > 16.0);
        assert!(emoji.height >= 16.0);
    }

    #[test]
    fn shadow_dom_flat_tree_lays_out_slotted_children_and_intersection_ratio() {
        let html = r#"
            <div id="host">
                <template shadowrootmode="open">
                    <style>
                        :host { display: flex; width: 300px; height: 60px; }
                        ::slotted(.slot-a) { width: 100px; height: 60px; }
                        ::slotted(.slot-b) { width: 200px; height: 60px; }
                    </style>
                    <slot name="left"></slot>
                    <slot name="right"></slot>
                </template>
                <div id="a" class="slot-a" slot="left"></div>
                <div id="b" class="slot-b" slot="right"></div>
                <div id="unslotted" slot="nowhere"></div>
            </div>
        "#;
        let (doc, tree) = layout_html(html, "body { margin: 0px; }", 400.0, 200.0);
        let a = find_by_id(&doc, "a");
        let b = find_by_id(&doc, "b");
        let unslotted = find_by_id(&doc, "unslotted");

        let box_a = tree.box_for_node(a).expect("slotted a box");
        let box_b = tree.box_for_node(b).expect("slotted b box");
        assert!(approx(box_a.border_box.x, 0.0));
        assert!(approx(box_a.border_box.width, 100.0));
        assert!(approx(box_b.border_box.x, 100.0));
        assert!(approx(box_b.border_box.width, 200.0));
        // Unslotted light-DOM child is excluded from the flat layout tree
        assert!(tree.box_for_node(unslotted).is_none());

        // Intersection ratio helper check (50% visible vertically)
        let vp = Rect::new(0.0, 0.0, 200.0, 100.0);
        let half = Rect::new(0.0, 50.0, 100.0, 100.0);
        let (is_inter, inter_rect, ratio) = compute_intersection_ratio(half, vp);
        assert!(is_inter);
        assert!(approx(inter_rect.height, 50.0));
        assert!((ratio - 0.5).abs() < 0.01);
    }
}
