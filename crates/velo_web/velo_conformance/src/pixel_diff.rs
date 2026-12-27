//! Deterministic Pixel-Diff Rendering Conformance Harness (`pixel_diff_harness`):
//! renders HTML/CSS/Flexbox/CSS Grid/Shadow DOM reference pages through the full
//! `velo-dom -> velo-style -> velo-layout -> velo-paint` software pipeline and compares
//! RGBA pixels with configurable per-channel tolerance.

use crate::ConformanceSummary;
use std::collections::HashMap;
use velo_dom::parse_html;
use velo_layout::{DeterministicTextShaper, compute_layout_with_shaper};
use velo_paint::{Framebuffer, ImageCache, build_display_list, rasterize_software};
use velo_style::{
    MediaContext, OriginStylesheet, Rgba, StyleOrigin, compute_styles, parse_stylesheet,
};

/// Pixel comparison report for a single rendering conformance scene.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PixelDiffResult {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub total_pixels: usize,
    pub mismatched_pixels: usize,
    pub max_channel_delta: u8,
    pub passed: bool,
}

/// Renders an HTML + CSS document headlessly with deterministic text metrics into an RGBA `Framebuffer`.
#[must_use]
pub fn render_html_to_framebuffer(html: &str, css: &str, width: u32, height: u32) -> Framebuffer {
    let parsed = parse_html(html);
    let mut sheets = Vec::new();
    if !css.trim().is_empty() {
        sheets.push(OriginStylesheet {
            origin: StyleOrigin::Author,
            sheet: parse_stylesheet(css),
        });
    }
    for style_node in parsed.document.find_all_tags(parsed.document.root, "style") {
        let inside_shadow = parsed.document.node(style_node).parent.is_some_and(|p| {
            matches!(
                parsed.document.node(p).data,
                velo_dom::NodeData::ShadowRoot { .. }
            )
        });
        if !inside_shadow {
            let text = parsed.document.text_content(style_node);
            sheets.push(OriginStylesheet {
                origin: StyleOrigin::Author,
                sheet: parse_stylesheet(&text),
            });
        }
    }
    let media = MediaContext {
        viewport_width: width as f32,
        viewport_height: height as f32,
        prefers_dark: false,
    };
    let styles = compute_styles(&parsed.document, &sheets, media, &HashMap::new());
    let layout = compute_layout_with_shaper(
        &parsed.document,
        &styles,
        width as f32,
        height as f32,
        0.0,
        0.0,
        &DeterministicTextShaper,
    );
    let list = build_display_list(&parsed.document, &styles, &layout);
    let cache = ImageCache::new(4 * 1024 * 1024);
    rasterize_software(&list, &cache, Rgba::WHITE)
}

/// Compares `actual` against `expected_rgba` with per-channel tolerance `channel_tolerance`
/// and maximum allowed mismatched pixel count `max_mismatched`.
#[must_use]
pub fn compare_framebuffers(
    name: impl Into<String>,
    actual: &Framebuffer,
    expected_rgba: &[u8],
    channel_tolerance: u8,
    max_mismatched: usize,
) -> PixelDiffResult {
    let total_pixels = (actual.width as usize) * (actual.height as usize);
    let expected_len = total_pixels * 4;
    if actual.pixels.len() != expected_len || expected_rgba.len() != expected_len {
        return PixelDiffResult {
            name: name.into(),
            width: actual.width,
            height: actual.height,
            total_pixels,
            mismatched_pixels: total_pixels,
            max_channel_delta: 255,
            passed: false,
        };
    }

    let mut mismatched = 0usize;
    let mut max_delta = 0_u8;
    for (act_px, exp_px) in actual
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(expected_rgba.as_chunks::<4>().0.iter())
    {
        let mut px_delta = 0_u8;
        for ch in 0..4 {
            px_delta = px_delta.max(act_px[ch].abs_diff(exp_px[ch]));
        }
        max_delta = max_delta.max(px_delta);
        if px_delta > channel_tolerance {
            mismatched += 1;
        }
    }

    PixelDiffResult {
        name: name.into(),
        width: actual.width,
        height: actual.height,
        total_pixels,
        mismatched_pixels: mismatched,
        max_channel_delta: max_delta,
        passed: mismatched <= max_mismatched,
    }
}

fn fill_expected_rect(
    buf: &mut [u8],
    fb_w: u32,
    rx: u32,
    ry: u32,
    rw: u32,
    rh: u32,
    rgba: [u8; 4],
) {
    for py in ry..ry + rh {
        for px in rx..rx + rw {
            let off = (py as usize * fb_w as usize + px as usize) * 4;
            if off + 3 < buf.len() {
                buf[off..off + 4].copy_from_slice(&rgba);
            }
        }
    }
}

/// Runs the built-in HTML/CSS/Flexbox/Grid/Shadow DOM pixel-diff reference suite.
#[must_use]
pub fn run_pixel_diff_suite() -> ConformanceSummary {
    let mut results = Vec::new();

    // 1. Block + Border Box Reference
    {
        let fb = render_html_to_framebuffer(
            r#"<div id="a"></div><div id="b"></div>"#,
            r"
            body { margin: 0px; }
            #a { position: absolute; left: 0px; top: 0px; width: 40px; height: 40px; background-color: #ff0000; }
            #b { position: absolute; left: 40px; top: 0px; width: 40px; height: 40px; background-color: #0000ff; }
            ",
            80,
            40,
        );
        let mut exp = [255_u8, 255, 255, 255].repeat(80 * 40);
        fill_expected_rect(&mut exp, 80, 0, 0, 40, 40, [255, 0, 0, 255]);
        fill_expected_rect(&mut exp, 80, 40, 0, 40, 40, [0, 0, 255, 255]);
        results.push(compare_framebuffers(
            "block-absolute-split",
            &fb,
            &exp,
            0,
            0,
        ));
    }

    // 2. Flexbox Row + Gap Reference
    {
        let fb = render_html_to_framebuffer(
            r#"<div id="row"><div id="c1"></div><div id="c2"></div></div>"#,
            r"
            body { margin: 0px; }
            #row { display: flex; gap: 10px; width: 90px; height: 30px; }
            #c1 { width: 40px; height: 30px; background-color: #00aa44; }
            #c2 { width: 40px; height: 30px; background-color: #ffaa00; }
            ",
            90,
            30,
        );
        let mut exp = [255_u8, 255, 255, 255].repeat(90 * 30);
        fill_expected_rect(&mut exp, 90, 0, 0, 40, 30, [0, 170, 68, 255]);
        fill_expected_rect(&mut exp, 90, 50, 0, 40, 30, [255, 170, 0, 255]);
        results.push(compare_framebuffers("flexbox-row-gap", &fb, &exp, 0, 0));
    }

    // 3. CSS Grid 2x2 Reference
    {
        let fb = render_html_to_framebuffer(
            r#"<div id="g"><div id="q1"></div><div id="q2"></div><div id="q3"></div><div id="q4"></div></div>"#,
            r"
            body { margin: 0px; }
            #g { display: grid; width: 60px; grid-template-columns: 30px 30px; grid-template-rows: 20px 20px; }
            #q1 { background-color: #112233; }
            #q2 { background-color: #445566; }
            #q3 { background-color: #778899; }
            #q4 { background-color: #aabbcc; }
            ",
            60,
            40,
        );
        let mut exp = [255_u8, 255, 255, 255].repeat(60 * 40);
        fill_expected_rect(&mut exp, 60, 0, 0, 30, 20, [0x11, 0x22, 0x33, 255]);
        fill_expected_rect(&mut exp, 60, 30, 0, 30, 20, [0x44, 0x55, 0x66, 255]);
        fill_expected_rect(&mut exp, 60, 0, 20, 30, 20, [0x77, 0x88, 0x99, 255]);
        fill_expected_rect(&mut exp, 60, 30, 20, 30, 20, [0xaa, 0xbb, 0xcc, 255]);
        results.push(compare_framebuffers("css-grid-2x2", &fb, &exp, 0, 0));
    }

    // 4. Declarative Shadow DOM + `:host` + `::slotted()` Scoped Styling Reference
    {
        let fb = render_html_to_framebuffer(
            r#"<x-card id="host">
                <template shadowrootmode="open">
                    <style>
                        :host { display: block; width: 60px; height: 40px; background-color: #202020; }
                        ::slotted(.badge) { display: block; width: 30px; height: 20px; background-color: #00ccff; }
                    </style>
                    <slot></slot>
                </template>
                <div class="badge"></div>
            </x-card>"#,
            "body { margin: 0px; }",
            60,
            40,
        );
        let mut exp = [255_u8, 255, 255, 255].repeat(60 * 40);
        fill_expected_rect(&mut exp, 60, 0, 0, 60, 40, [0x20, 0x20, 0x20, 255]);
        fill_expected_rect(&mut exp, 60, 0, 0, 30, 20, [0x00, 0xcc, 0xff, 255]);
        results.push(compare_framebuffers(
            "shadow-dom-host-and-slotted",
            &fb,
            &exp,
            0,
            0,
        ));
    }

    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut failures = Vec::new();
    for res in results {
        if res.passed {
            passed += 1;
        } else {
            failed += 1;
            failures.push(format!(
                "{}: {}/{} mismatched pixels (max delta {})",
                res.name, res.mismatched_pixels, res.total_pixels, res.max_channel_delta
            ));
        }
    }

    ConformanceSummary {
        suite: String::from("pixel-diff-harness"),
        passed,
        failed,
        pending: 0,
        failures,
    }
}
