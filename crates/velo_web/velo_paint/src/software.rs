//! Deterministic software RGBA rasterizer for headless pixel-diff verification
//! and CPU fallback compositing.

use crate::display_list::{DisplayList, PaintCommand};
use crate::glyph::{PAD, glyph_mask};
use crate::images::{DecodedImage, ImageCache};
use crate::video::{VideoFrameSurface, VideoSurfaceRegistry};
use velo_layout::{FontSpec, Rect};
use velo_style::Rgba;

/// 8-bit sRGBA pixel surface produced by the software rasterizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Framebuffer {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Framebuffer {
    #[must_use]
    pub fn new(width: u32, height: u32, clear: Rgba) -> Self {
        let count = (width as usize) * (height as usize);
        let mut pixels = vec![0_u8; count * 4];
        for px in pixels.as_chunks_mut::<4>().0 {
            px[0] = clear.r;
            px[1] = clear.g;
            px[2] = clear.b;
            px[3] = clear.a;
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    /// Reads the `[r, g, b, a]` pixel at `(x, y)` (returns transparent if out of bounds).
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return [0, 0, 0, 0];
        }
        let idx = ((y * self.width + x) * 4) as usize;
        [
            self.pixels[idx],
            self.pixels[idx + 1],
            self.pixels[idx + 2],
            self.pixels[idx + 3],
        ]
    }

    /// Computes fraction of differing pixels (`0.0..=1.0`) between two framebuffers within `tolerance`.
    #[must_use]
    pub fn diff_ratio(&self, other: &Self, tolerance: u8) -> f32 {
        if self.width != other.width || self.height != other.height {
            return 1.0;
        }
        let total = (self.width as usize) * (self.height as usize);
        if total == 0 {
            return 0.0;
        }
        let mut diff = 0_usize;
        for (a, b) in self
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(other.pixels.as_chunks::<4>().0)
        {
            if a[0].abs_diff(b[0]) > tolerance
                || a[1].abs_diff(b[1]) > tolerance
                || a[2].abs_diff(b[2]) > tolerance
                || a[3].abs_diff(b[3]) > tolerance
            {
                diff += 1;
            }
        }
        (diff as f32) / (total as f32)
    }

    fn blend_pixel(&mut self, x: i32, y: i32, src: Rgba, opacity: f32) {
        if x < 0 || y < 0 || (x as u32) >= self.width || (y as u32) >= self.height {
            return;
        }
        let sa = (f32::from(src.a) / 255.0) * opacity.clamp(0.0, 1.0);
        if sa <= 0.0 {
            return;
        }
        let idx = (((y as u32) * self.width + (x as u32)) * 4) as usize;
        if sa >= 0.999 {
            self.pixels[idx] = src.r;
            self.pixels[idx + 1] = src.g;
            self.pixels[idx + 2] = src.b;
            self.pixels[idx + 3] = 255;
            return;
        }
        let inv = 1.0 - sa;
        let dr = f32::from(self.pixels[idx]);
        let dg = f32::from(self.pixels[idx + 1]);
        let db = f32::from(self.pixels[idx + 2]);
        let da = f32::from(self.pixels[idx + 3]) / 255.0;

        let out_a = sa + da * inv;
        let out_r = (f32::from(src.r) * sa + dr * inv).clamp(0.0, 255.0);
        let out_g = (f32::from(src.g) * sa + dg * inv).clamp(0.0, 255.0);
        let out_b = (f32::from(src.b) * sa + db * inv).clamp(0.0, 255.0);

        self.pixels[idx] = out_r.round() as u8;
        self.pixels[idx + 1] = out_g.round() as u8;
        self.pixels[idx + 2] = out_b.round() as u8;
        self.pixels[idx + 3] = (out_a * 255.0).clamp(0.0, 255.0).round() as u8;
    }
}

/// Rasterizes an entire `DisplayList` deterministically into an RGBA `Framebuffer`.
#[must_use]
pub fn rasterize_software(list: &DisplayList, images: &ImageCache, clear: Rgba) -> Framebuffer {
    let empty_videos = VideoSurfaceRegistry::new();
    rasterize_software_with_video(list, images, &empty_videos, clear)
}

/// Rasterizes an entire `DisplayList` including live RGBA8/NV12 `<video>` surfaces.
#[must_use]
pub fn rasterize_software_with_video(
    list: &DisplayList,
    images: &ImageCache,
    videos: &VideoSurfaceRegistry,
    clear: Rgba,
) -> Framebuffer {
    let w = (list.viewport.width.ceil().max(1.0)) as u32;
    let h = (list.viewport.height.ceil().max(1.0)) as u32;
    let mut fb = Framebuffer::new(w, h, clear);
    let full_clip = Rect::new(0.0, 0.0, w as f32, h as f32);
    execute_commands(&mut fb, list, images, videos, full_clip);
    fb
}

/// Repaints only `dirty_rects` in an existing `Framebuffer` (preserving pixels outside damage).
pub fn rasterize_dirty_rects(
    fb: &mut Framebuffer,
    list: &DisplayList,
    images: &ImageCache,
    clear: Rgba,
    dirty_rects: &[Rect],
) {
    let empty_videos = VideoSurfaceRegistry::new();
    rasterize_dirty_rects_with_video(fb, list, images, &empty_videos, clear, dirty_rects);
}

/// Repaints only `dirty_rects` including live RGBA8/NV12 `<video>` surfaces.
pub fn rasterize_dirty_rects_with_video(
    fb: &mut Framebuffer,
    list: &DisplayList,
    images: &ImageCache,
    videos: &VideoSurfaceRegistry,
    clear: Rgba,
    dirty_rects: &[Rect],
) {
    let bounds = Rect::new(0.0, 0.0, fb.width as f32, fb.height as f32);
    for &dirty in dirty_rects {
        let Some(clipped) = dirty.intersect(bounds) else {
            continue;
        };
        fill_rect_clipped(fb, clipped, clear, clipped, 1.0);
        execute_commands(fb, list, images, videos, clipped);
    }
}

fn execute_commands(
    fb: &mut Framebuffer,
    list: &DisplayList,
    images: &ImageCache,
    videos: &VideoSurfaceRegistry,
    root_clip: Rect,
) {
    let mut clips: Vec<Option<Rect>> = vec![Some(root_clip)];
    let mut opacities: Vec<f32> = vec![1.0];

    for cmd in &list.commands {
        let active_clip = clips.last().copied().flatten();
        let active_opacity = opacities.last().copied().unwrap_or(1.0);

        match cmd {
            PaintCommand::PushClip(r) => {
                let next = active_clip.and_then(|c| c.intersect(*r));
                clips.push(next);
            }
            PaintCommand::PopClip => {
                if clips.len() > 1 {
                    let _ = clips.pop();
                }
            }
            PaintCommand::PushOpacity(o) => {
                opacities.push((active_opacity * o).clamp(0.0, 1.0));
            }
            PaintCommand::PopOpacity => {
                if opacities.len() > 1 {
                    let _ = opacities.pop();
                }
            }
            PaintCommand::FillRect { rect, color } => {
                if let Some(clip) = active_clip {
                    fill_rect_clipped(fb, *rect, *color, clip, active_opacity);
                }
            }
            PaintCommand::FillRoundedRect {
                rect,
                radius,
                color,
            } => {
                if let Some(clip) = active_clip {
                    fill_rounded_rect(fb, *rect, *radius, *color, clip, active_opacity);
                }
            }
            PaintCommand::StrokeBorder {
                rect,
                widths,
                radius,
                color,
            } => {
                if let Some(clip) = active_clip {
                    stroke_border(fb, *rect, *widths, *radius, *color, clip, active_opacity);
                }
            }
            PaintCommand::BoxShadow {
                rect,
                offset_x,
                offset_y,
                blur,
                radius,
                color,
            } => {
                if let Some(clip) = active_clip {
                    draw_box_shadow(
                        fb,
                        *rect,
                        *offset_x,
                        *offset_y,
                        *blur,
                        *radius,
                        *color,
                        clip,
                        active_opacity,
                    );
                }
            }
            PaintCommand::LinearGradient {
                rect,
                angle_deg,
                start_color,
                end_color,
            } => {
                if let Some(clip) = active_clip {
                    draw_linear_gradient(
                        fb,
                        *rect,
                        *angle_deg,
                        *start_color,
                        *end_color,
                        clip,
                        active_opacity,
                    );
                }
            }
            PaintCommand::DrawImage { rect, key } => {
                if let Some(clip) = active_clip
                    && let Some(img) = images.peek(key)
                {
                    blit_image(fb, *rect, img, clip, active_opacity);
                }
            }
            PaintCommand::DrawVideoFrame { rect, surface, .. } => {
                if let Some(clip) = active_clip
                    && let Some(frame) = videos.get(*surface)
                {
                    blit_video_surface(fb, *rect, frame, clip, active_opacity);
                }
            }
            PaintCommand::DrawText {
                x,
                y,
                height,
                text,
                font,
                color,
                ..
            } => {
                if let Some(clip) = active_clip {
                    draw_text(
                        fb,
                        (*x, *y, *height),
                        text,
                        *font,
                        *color,
                        clip,
                        active_opacity,
                    );
                }
            }
        }
    }
}

fn fill_rect_clipped(fb: &mut Framebuffer, rect: Rect, color: Rgba, clip: Rect, opacity: f32) {
    let Some(area) = rect.intersect(clip) else {
        return;
    };
    let x0 = area.x.floor().max(0.0) as i32;
    let y0 = area.y.floor().max(0.0) as i32;
    let x1 = area.right().ceil().min(fb.width as f32) as i32;
    let y1 = area.bottom().ceil().min(fb.height as f32) as i32;
    if color.a == 255 && opacity >= 0.999 && x0 < x1 {
        let stride = fb.width as usize * 4;
        for py in y0..y1 {
            let row = py as usize * stride;
            let span = &mut fb.pixels[row + x0 as usize * 4..row + x1 as usize * 4];
            for px in span.as_chunks_mut::<4>().0 {
                *px = [color.r, color.g, color.b, 255];
            }
        }
        return;
    }
    for py in y0..y1 {
        for px in x0..x1 {
            fb.blend_pixel(px, py, color, opacity);
        }
    }
}

fn signed_dist_rounded_rect(px: f32, py: f32, rect: Rect, radius: f32) -> f32 {
    let r = radius.min(rect.width * 0.5).min(rect.height * 0.5).max(0.0);
    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;
    let hx = (rect.width * 0.5 - r).max(0.0);
    let hy = (rect.height * 0.5 - r).max(0.0);
    let dx = (px - cx).abs() - hx;
    let dy = (py - cy).abs() - hy;
    let outside = dx.max(0.0).hypot(dy.max(0.0));
    let inside = dx.max(dy).min(0.0);
    outside + inside - r
}

fn fill_rounded_rect(
    fb: &mut Framebuffer,
    rect: Rect,
    radius: f32,
    color: Rgba,
    clip: Rect,
    opacity: f32,
) {
    let Some(area) = rect.intersect(clip) else {
        return;
    };
    let x0 = area.x.floor().max(0.0) as i32;
    let y0 = area.y.floor().max(0.0) as i32;
    let x1 = area.right().ceil().min(fb.width as f32) as i32;
    let y1 = area.bottom().ceil().min(fb.height as f32) as i32;
    for py in y0..y1 {
        for px in x0..x1 {
            let sd = signed_dist_rounded_rect(px as f32 + 0.5, py as f32 + 0.5, rect, radius);
            if sd <= 0.0 {
                fb.blend_pixel(px, py, color, opacity);
            }
        }
    }
}

fn stroke_border(
    fb: &mut Framebuffer,
    rect: Rect,
    widths: [f32; 4],
    radius: f32,
    color: Rgba,
    clip: Rect,
    opacity: f32,
) {
    let Some(area) = rect.intersect(clip) else {
        return;
    };
    let [bt, br, bb, bl] = widths;
    let inner = Rect::new(
        rect.x + bl,
        rect.y + bt,
        (rect.width - bl - br).max(0.0),
        (rect.height - bt - bb).max(0.0),
    );
    let inner_r = (radius - bt.max(bl)).max(0.0);
    let x0 = area.x.floor().max(0.0) as i32;
    let y0 = area.y.floor().max(0.0) as i32;
    let x1 = area.right().ceil().min(fb.width as f32) as i32;
    let y1 = area.bottom().ceil().min(fb.height as f32) as i32;
    for py in y0..y1 {
        for px in x0..x1 {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;
            let inside_outer = if radius > 0.0 {
                signed_dist_rounded_rect(fx, fy, rect, radius) <= 0.0
            } else {
                rect.contains(fx, fy)
            };
            if !inside_outer {
                continue;
            }
            let inside_inner = inner.width > 0.0
                && inner.height > 0.0
                && if inner_r > 0.0 {
                    signed_dist_rounded_rect(fx, fy, inner, inner_r) <= 0.0
                } else {
                    inner.contains(fx, fy)
                };
            if !inside_inner {
                fb.blend_pixel(px, py, color, opacity);
            }
        }
    }
}

fn draw_box_shadow(
    fb: &mut Framebuffer,
    rect: Rect,
    offset_x: f32,
    offset_y: f32,
    blur: f32,
    radius: f32,
    color: Rgba,
    clip: Rect,
    opacity: f32,
) {
    let shifted = Rect::new(
        rect.x + offset_x,
        rect.y + offset_y,
        rect.width,
        rect.height,
    );
    let expanded = Rect::new(
        shifted.x - blur,
        shifted.y - blur,
        shifted.width + blur * 2.0,
        shifted.height + blur * 2.0,
    );
    let Some(area) = expanded.intersect(clip) else {
        return;
    };
    let x0 = area.x.floor().max(0.0) as i32;
    let y0 = area.y.floor().max(0.0) as i32;
    let x1 = area.right().ceil().min(fb.width as f32) as i32;
    let y1 = area.bottom().ceil().min(fb.height as f32) as i32;
    for py in y0..y1 {
        for px in x0..x1 {
            let sd = signed_dist_rounded_rect(px as f32 + 0.5, py as f32 + 0.5, shifted, radius);
            let factor = if sd <= 0.0 {
                1.0
            } else if blur > 0.0 && sd < blur {
                1.0 - (sd / blur)
            } else {
                0.0
            };
            if factor > 0.0 {
                fb.blend_pixel(px, py, color, opacity * factor);
            }
        }
    }
}

fn draw_linear_gradient(
    fb: &mut Framebuffer,
    rect: Rect,
    angle_deg: f32,
    start_color: Rgba,
    end_color: Rgba,
    clip: Rect,
    opacity: f32,
) {
    let Some(area) = rect.intersect(clip) else {
        return;
    };
    // CSS gradient angle: 0deg = bottom-to-top, 90deg = left-to-right, 180deg = top-to-bottom
    let rad = (angle_deg - 90.0).to_radians();
    let dir_x = rad.cos();
    let dir_y = rad.sin();
    let x0 = area.x.floor().max(0.0) as i32;
    let y0 = area.y.floor().max(0.0) as i32;
    let x1 = area.right().ceil().min(fb.width as f32) as i32;
    let y1 = area.bottom().ceil().min(fb.height as f32) as i32;

    for py in y0..y1 {
        for px in x0..x1 {
            let u = ((px as f32 + 0.5) - rect.x) / rect.width.max(1.0) - 0.5;
            let v = ((py as f32 + 0.5) - rect.y) / rect.height.max(1.0) - 0.5;
            let t = (u * dir_x + v * dir_y + 0.5).clamp(0.0, 1.0);
            let c = Rgba::new(
                lerp_u8(start_color.r, end_color.r, t),
                lerp_u8(start_color.g, end_color.g, t),
                lerp_u8(start_color.b, end_color.b, t),
                lerp_u8(start_color.a, end_color.a, t),
            );
            fb.blend_pixel(px, py, c, opacity);
        }
    }
}

fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t)
        .clamp(0.0, 255.0)
        .round() as u8
}

fn blit_image(fb: &mut Framebuffer, rect: Rect, img: &DecodedImage, clip: Rect, opacity: f32) {
    if img.width == 0 || img.height == 0 {
        return;
    }
    let Some(area) = rect.intersect(clip) else {
        return;
    };
    let x0 = area.x.floor().max(0.0) as i32;
    let y0 = area.y.floor().max(0.0) as i32;
    let x1 = area.right().ceil().min(fb.width as f32) as i32;
    let y1 = area.bottom().ceil().min(fb.height as f32) as i32;

    for py in y0..y1 {
        for px in x0..x1 {
            let u = (((px as f32 + 0.5) - rect.x) / rect.width.max(1.0)).clamp(0.0, 0.9999);
            let v = (((py as f32 + 0.5) - rect.y) / rect.height.max(1.0)).clamp(0.0, 0.9999);
            let sx = (u * (img.width as f32)) as u32;
            let sy = (v * (img.height as f32)) as u32;
            let p = img.pixel(sx, sy);
            fb.blend_pixel(px, py, Rgba::new(p[0], p[1], p[2], p[3]), opacity);
        }
    }
}

fn blit_video_surface(
    fb: &mut Framebuffer,
    rect: Rect,
    frame: &VideoFrameSurface,
    clip: Rect,
    opacity: f32,
) {
    let Some(vis) = rect.intersect(clip) else {
        return;
    };
    if frame.width == 0 || frame.height == 0 {
        return;
    }
    let x0 = vis.x.floor() as i32;
    let y0 = vis.y.floor() as i32;
    let x1 = vis.right().ceil() as i32;
    let y1 = vis.bottom().ceil() as i32;

    for py in y0..y1 {
        for px in x0..x1 {
            let u = (((px as f32 + 0.5) - rect.x) / rect.width.max(1.0)).clamp(0.0, 0.9999);
            let v = (((py as f32 + 0.5) - rect.y) / rect.height.max(1.0)).clamp(0.0, 0.9999);
            let sx = (u * (frame.width as f32)) as u32;
            let sy = (v * (frame.height as f32)) as u32;
            let c = frame.sample_rgba(sx, sy);
            fb.blend_pixel(px, py, c, opacity);
        }
    }
}

/// Blends the shaped glyphs of one line, vertically centred in its line box.
fn draw_text(
    fb: &mut Framebuffer,
    (x, y, line_box): (f32, f32, f32),
    text: &str,
    font: FontSpec,
    color: Rgba,
    clip: Rect,
    opacity: f32,
) {
    // Nothing of this line can be visible: skip shaping it altogether.
    if y > clip.bottom() || y + line_box < clip.y || x > clip.right() {
        return;
    }
    let Some(mask) = glyph_mask(text, font) else {
        draw_software_text(fb, x, y, text, font.size, color, clip, opacity);
        return;
    };
    let left = x.round() as i32 - PAD;
    let top = (y + (line_box - mask.line_height) * 0.5).round() as i32 - PAD;
    let x0 = left.max(clip.x.floor() as i32).max(0);
    let y0 = top.max(clip.y.floor() as i32).max(0);
    let x1 = (left + mask.width)
        .min(clip.right().ceil() as i32)
        .min(fb.width as i32);
    let y1 = (top + mask.height)
        .min(clip.bottom().ceil() as i32)
        .min(fb.height as i32);
    for py in y0..y1 {
        let row = ((py - top) * mask.width) as usize;
        for px in x0..x1 {
            let coverage = mask.coverage[row + (px - left) as usize];
            if coverage > 0 {
                fb.blend_pixel(px, py, color, opacity * f32::from(coverage) / 255.0);
            }
        }
    }
}

/// Fallback for hosts without Direct2D: one solid block per non-space character.
fn draw_software_text(
    fb: &mut Framebuffer,
    x: f32,
    y: f32,
    text: &str,
    font_size: f32,
    color: Rgba,
    clip: Rect,
    opacity: f32,
) {
    let advance = (font_size * 0.56).max(4.0);
    let glyph_w = (advance * 0.72).max(2.0);
    let glyph_h = (font_size * 0.75).max(4.0);
    let baseline_y = y + font_size * 0.15;
    let mut cursor_x = x;

    for ch in text.chars() {
        if !ch.is_whitespace() {
            let glyph_rect = Rect::new(cursor_x, baseline_y, glyph_w, glyph_h);
            fill_rect_clipped(fb, glyph_rect, color, clip, opacity);
        }
        cursor_x += if ch == ' ' { advance * 0.55 } else { advance };
    }
}
