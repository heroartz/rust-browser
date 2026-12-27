//! `velo-paint` — Retained Display List, Dirty-Rect Damage Tracking, Deterministic
//! Software RGBA Rasterizer, Windows Direct2D GPU Path, PNG/JPEG/WebP Decoders,
//! and Byte-Bounded LRU Image Cache.

pub mod d2d;
pub mod display_list;
mod glyph;
pub mod images;
pub mod software;
pub mod video;

pub use d2d::{D2DCompositor, D2DError};
pub use display_list::{
    DamageTracker, DisplayList, PaintCommand, build_display_list, build_display_list_with_video,
};
pub use glyph::release_text_resources;
pub use images::{DecodedImage, ImageCache, ImageDecodeError, decode_image};
pub use software::{
    Framebuffer, rasterize_dirty_rects, rasterize_dirty_rects_with_video, rasterize_software,
    rasterize_software_with_video,
};
pub use video::{VideoFrameSurface, VideoPixelFormat, VideoSurfaceHandle, VideoSurfaceRegistry};

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use velo_dom::parse_html;
    use velo_layout::{DeterministicTextShaper, Rect, compute_layout_with_shaper};
    use velo_style::{
        MediaContext, OriginStylesheet, Rgba, StyleOrigin, compute_styles, parse_stylesheet,
    };

    fn make_2x2_png(color: [u8; 4]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut buf, 2, 2);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().expect("png header");
            let mut data = Vec::with_capacity(16);
            for _ in 0..4 {
                data.extend_from_slice(&color);
            }
            writer.write_image_data(&data).expect("png pixels");
        }
        buf
    }

    #[test]
    fn png_decode_and_lru_image_cache_eviction_honor_byte_budget() {
        let red_png = make_2x2_png([255, 0, 0, 255]);
        let img = decode_image(&red_png).expect("decode png");
        assert_eq!(img.width, 2);
        assert_eq!(img.height, 2);
        assert_eq!(img.pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(img.byte_len(), 16);

        // Cache budget of 32 bytes holds at most two 2x2 RGBA images (16 bytes each)
        let mut cache = ImageCache::new(32);
        cache.insert("a.png", img.clone());
        cache.insert("b.png", img.clone());
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.current_bytes(), 32);

        // Touch `a.png` so `b.png` becomes least-recently used
        assert!(cache.get("a.png").is_some());
        cache.insert("c.png", img);
        assert_eq!(cache.len(), 2);
        assert!(cache.peek("a.png").is_some());
        assert!(cache.peek("c.png").is_some());
        assert!(cache.peek("b.png").is_none());
    }

    #[test]
    fn software_rasterizer_paints_rects_rounded_borders_gradients_opacity_clip_and_images() {
        let html = r#"
            <div id="solid"></div>
            <div id="rounded"></div>
            <div id="grad"></div>
            <div id="clipbox"><div id="inner"></div></div>
            <img id="pic" src="dot.png">
        "#;
        let css = r"
            #solid { position: absolute; left: 0px; top: 0px; width: 40px; height: 40px; background-color: #ff0000; border: 4px solid #0000ff; box-sizing: border-box; }
            #rounded { position: absolute; left: 50px; top: 0px; width: 40px; height: 40px; background-color: #00ff00; border-radius: 12px; opacity: 0.5; }
            #grad { position: absolute; left: 100px; top: 0px; width: 40px; height: 40px; background-image: linear-gradient(to right, #000000, #ffffff); }
            #clipbox { position: absolute; left: 0px; top: 50px; width: 20px; height: 20px; overflow: hidden; }
            #inner { width: 50px; height: 20px; background-color: #ff00ff; }
            #pic { position: absolute; left: 50px; top: 50px; width: 20px; height: 20px; }
        ";
        let parsed = parse_html(html);
        let sheet = OriginStylesheet {
            origin: StyleOrigin::Author,
            sheet: parse_stylesheet(css),
        };
        let styles = compute_styles(
            &parsed.document,
            &[sheet],
            MediaContext::default(),
            &HashMap::new(),
        );
        let layout = compute_layout_with_shaper(
            &parsed.document,
            &styles,
            160.0,
            100.0,
            0.0,
            0.0,
            &DeterministicTextShaper,
        );
        let list = build_display_list(&parsed.document, &styles, &layout);

        let mut cache = ImageCache::new(1024);
        cache.insert(
            "dot.png",
            decode_image(&make_2x2_png([10, 200, 250, 255])).expect("img"),
        );
        let fb = rasterize_software(&list, &cache, Rgba::WHITE);

        // Border pixel at (1, 1) is blue; interior pixel at (20, 20) is red
        assert_eq!(fb.pixel(1, 1), [0, 0, 255, 255]);
        assert_eq!(fb.pixel(20, 20), [255, 0, 0, 255]);

        // Rounded corner at (50, 0) stays white (outside r=12 corner); center (70, 20) is 50% green over white
        assert_eq!(fb.pixel(50, 0), [255, 255, 255, 255]);
        let blended = fb.pixel(70, 20);
        assert!(blended[1] > 240 && blended[0] < 140 && blended[0] > 110);

        // Linear gradient left (101, 20) is dark, right (138, 20) is light
        assert!(fb.pixel(101, 20)[0] < 30);
        assert!(fb.pixel(138, 20)[0] > 225);

        // Overflow clip: inside (10, 60) is magenta; outside clip (30, 60) stays white
        assert_eq!(fb.pixel(10, 60), [255, 0, 255, 255]);
        assert_eq!(fb.pixel(30, 60), [255, 255, 255, 255]);

        // Image blit at (60, 60) matches decoded PNG RGBA
        assert_eq!(fb.pixel(60, 60), [10, 200, 250, 255]);
    }

    #[test]
    fn damage_tracker_reports_zero_dirty_rects_when_unchanged_and_exact_region_on_change() {
        let mut tracker = DamageTracker::new();
        let list1 = DisplayList {
            viewport: Rect::new(0.0, 0.0, 200.0, 200.0),
            commands: vec![PaintCommand::FillRect {
                rect: Rect::new(10.0, 10.0, 30.0, 30.0),
                color: Rgba::BLACK,
            }],
        };
        let first = tracker.diff_and_update(&list1);
        assert_eq!(first, vec![list1.viewport]);

        let unchanged = tracker.diff_and_update(&list1);
        assert_eq!(unchanged, Vec::<Rect>::new());

        let mut list2 = list1.clone();
        list2.commands[0] = PaintCommand::FillRect {
            rect: Rect::new(10.0, 10.0, 30.0, 30.0),
            color: Rgba::WHITE,
        };
        let dirty = tracker.diff_and_update(&list2);
        assert_eq!(dirty, vec![Rect::new(10.0, 10.0, 30.0, 30.0)]);
    }

    #[test]
    fn direct2d_compositor_initializes_on_windows() {
        let d2d = D2DCompositor::new();
        assert!(d2d.is_available());
    }

    #[test]
    fn video_surface_composites_nv12_and_repaints_only_dirty_video_rect() {
        let html = r#"<div id="bg"></div><video id="v"></video>"#;
        let css = r"
            #bg { position: absolute; left: 0px; top: 0px; width: 100px; height: 100px; background-color: #202020; }
            #v  { position: absolute; left: 20px; top: 20px; width: 40px; height: 30px; }
        ";
        let parsed = parse_html(html);
        let sheet = OriginStylesheet {
            origin: StyleOrigin::Author,
            sheet: parse_stylesheet(css),
        };
        let styles = compute_styles(
            &parsed.document,
            &[sheet],
            MediaContext::default(),
            &HashMap::new(),
        );
        let layout = compute_layout_with_shaper(
            &parsed.document,
            &styles,
            100.0,
            100.0,
            0.0,
            0.0,
            &DeterministicTextShaper,
        );
        let vid_node = parsed
            .document
            .find_first_tag(parsed.document.root, "video")
            .expect("video node");

        let handle = VideoSurfaceHandle(1);
        let mut videos = VideoSurfaceRegistry::new();
        // Frame 1: 2x2 NV12 green-ish frame (Y=180, U=60, V=60 -> strong green)
        videos.upsert(
            handle,
            VideoFrameSurface {
                width: 2,
                height: 2,
                format: VideoPixelFormat::Nv12,
                data: vec![180, 180, 180, 180, 60, 60],
                dxgi_handle: None,
                frame_seq: 1,
            },
        );
        let mut bindings = HashMap::new();
        bindings.insert(vid_node, (handle, 1));
        let list1 = build_display_list_with_video(&parsed.document, &styles, &layout, &bindings);
        let mut tracker = DamageTracker::new();
        let _ = tracker.diff_and_update(&list1);

        let cache = ImageCache::new(1024);
        let mut fb = rasterize_software_with_video(&list1, &cache, &videos, Rgba::WHITE);
        let px_v1 = fb.pixel(35, 35);
        assert!(
            px_v1[1] > px_v1[0] && px_v1[1] > px_v1[2],
            "NV12 frame 1 should be green, got {px_v1:?}"
        );
        assert_eq!(fb.pixel(5, 5), [0x20, 0x20, 0x20, 255]);

        // Frame 2: RGBA8 solid blue -> only video rect must be reported dirty!
        videos.upsert(
            handle,
            VideoFrameSurface {
                width: 2,
                height: 2,
                format: VideoPixelFormat::Rgba8,
                data: [0, 0, 255, 255].repeat(4),
                dxgi_handle: None,
                frame_seq: 2,
            },
        );
        bindings.insert(vid_node, (handle, 2));
        let list2 = build_display_list_with_video(&parsed.document, &styles, &layout, &bindings);
        let dirty = tracker.diff_and_update(&list2);
        assert_eq!(dirty, vec![Rect::new(20.0, 20.0, 40.0, 30.0)]);

        rasterize_dirty_rects_with_video(&mut fb, &list2, &cache, &videos, Rgba::WHITE, &dirty);
        assert_eq!(fb.pixel(35, 35), [0, 0, 255, 255]);
        assert_eq!(fb.pixel(5, 5), [0x20, 0x20, 0x20, 255]);
    }
}
