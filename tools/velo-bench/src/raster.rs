//! Pure-Rust `@2x` PNG rasterizer (`resvg` + `tiny-skia` + `fontdb` + `png`)
//! converting every Dark/Light vector SVG chart into crisp high-DPI PNG assets.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::sync::{Arc, OnceLock};

static FONT_DB: OnceLock<Arc<fontdb::Database>> = OnceLock::new();

fn system_fontdb() -> Arc<fontdb::Database> {
    Arc::clone(FONT_DB.get_or_init(|| {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        db.set_sans_serif_family("Segoe UI");
        db.set_monospace_family("Consolas");
        Arc::new(db)
    }))
}

/// Renders an SVG document string at `scale` (e.g. `2.0` for `@2x` 1600px wide PNG)
/// and writes a compressed RGBA8 PNG to `output_png_path`.
pub fn render_svg_to_png(
    svg_str: &str,
    scale: f32,
    output_png_path: &Path,
) -> Result<(u32, u32), String> {
    let options = resvg::usvg::Options {
        fontdb: system_fontdb(),
        font_family: String::from("Segoe UI"),
        ..resvg::usvg::Options::default()
    };

    let tree = resvg::usvg::Tree::from_str(svg_str, &options)
        .map_err(|e| format!("usvg parse failed: {e}"))?;

    let size = tree.size();
    let width = ((size.width() * scale).round() as u32).max(1);
    let height = ((size.height() * scale).round() as u32).max(1);

    let mut pixmap = tiny_skia::Pixmap::new(width, height)
        .ok_or_else(|| format!("tiny_skia::Pixmap allocation failed for {width}x{height}"))?;

    let transform = tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    // Convert premultiplied RGBA to straight RGBA for standard PNG output.
    let mut rgba = pixmap.take();
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a > 0 && a < 255 {
            let af = f32::from(a) / 255.0;
            px[0] = (f32::from(px[0]) / af).round().clamp(0.0, 255.0) as u8;
            px[1] = (f32::from(px[1]) / af).round().clamp(0.0, 255.0) as u8;
            px[2] = (f32::from(px[2]) / af).round().clamp(0.0, 255.0) as u8;
        }
    }

    if let Some(parent) = output_png_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create chart output dir failed: {e}"))?;
    }

    let file = File::create(output_png_path)
        .map_err(|e| format!("create png `{}` failed: {e}", output_png_path.display()))?;
    let writer = BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut png_writer = encoder
        .write_header()
        .map_err(|e| format!("png header write failed: {e}"))?;
    png_writer
        .write_image_data(&rgba)
        .map_err(|e| format!("png pixel write failed: {e}"))?;

    Ok((width, height))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn rasterizes_svg_to_valid_2x_png_with_expected_dimensions() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200" viewBox="0 0 400 200">
            <rect width="400" height="200" fill="#09090B"/>
            <rect x="20" y="20" width="180" height="40" rx="6" fill="#3B82F6"/>
            <text x="32" y="45" fill="#FAFAFA" font-family="Segoe UI" font-size="14">Velo Bench</text>
        </svg>"##;

        let out = std::env::temp_dir().join(format!("velo_bench_test_{}.png", std::process::id()));
        let (w, h) = render_svg_to_png(svg, 2.0, &out).expect("render @2x PNG");
        assert_eq!((w, h), (800, 400));

        let bytes = std::fs::read(&out).expect("read png bytes");
        assert!(bytes.len() > 500, "PNG must not be empty");
        assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");
        let _ = std::fs::remove_file(&out);
    }
}
