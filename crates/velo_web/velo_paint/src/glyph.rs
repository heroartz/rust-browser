//! Real glyph rasterization for the software compositor.
//!
//! DirectWrite shapes the run (with its own font fallback for Turkish, CJK, emoji ...)
//! and Direct2D draws it with grayscale antialiasing into an off-screen DIB. The
//! resulting coverage mask is cached and blended into the RGBA `Framebuffer`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::rc::Rc;
use velo_layout::{FontFamily, FontSpec, create_text_layout};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory,
    ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_TEXT_METRICS, DWriteCreateFactory, IDWriteFactory,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GdiFlush, HBITMAP, HDC, HGDIOBJ, SelectObject,
};
use windows_numerics::Vector2;

/// Transparent margin around a run so italics and wide accents are not cut off.
pub(crate) const PAD: i32 = 4;
const MAX_WIDTH: i32 = 8192;
const MAX_HEIGHT: i32 = 1024;
const CACHE_BYTES: usize = 6 * 1024 * 1024;

/// Coverage of one text run, `PAD` pixels larger than its layout box on every side.
pub(crate) struct GlyphMask {
    pub width: i32,
    pub height: i32,
    /// Height of the shaped line without padding.
    pub line_height: f32,
    pub coverage: Vec<u8>,
}

/// 32-bit top-down DIB that Direct2D draws into and the CPU reads back.
struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *const u8,
    width: i32,
    height: i32,
}

impl Surface {
    fn new(width: i32, height: i32) -> Option<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: the DC and bitmap are owned by the returned value and released in `Drop`;
        // `bits` stays valid for exactly as long as the bitmap does.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let mut bits = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(
                Some(dc),
                &raw const info,
                DIB_RGB_COLORS,
                &raw mut bits,
                None,
                0,
            ) else {
                let _ = DeleteDC(dc);
                return None;
            };
            let previous = SelectObject(dc, bitmap.into());
            Some(Self {
                dc,
                bitmap,
                previous,
                bits: bits.cast_const().cast(),
                width,
                height,
            })
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: restores the DC before deleting the objects created in `new`.
        unsafe {
            let _ = SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

type RunKey = (String, (u32, u16, FontFamily, bool));

struct GlyphRasterizer {
    // Declared before `surface`: the target must be released before the DC it is bound to.
    brush: ID2D1SolidColorBrush,
    target: ID2D1DCRenderTarget,
    surface: Surface,
    dwrite: IDWriteFactory,
    cache: HashMap<RunKey, Rc<GlyphMask>>,
    cached_bytes: usize,
}

impl GlyphRasterizer {
    fn new() -> Option<Self> {
        let surface = Surface::new(1024, 128)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        // SAFETY: standard factory calls; the target is single-threaded and lives in TLS.
        unsafe {
            let dwrite = DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED).ok()?;
            let factory =
                D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()?;
            let target = factory.CreateDCRenderTarget(&raw const props).ok()?;
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let white = D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            };
            let brush = target.CreateSolidColorBrush(&raw const white, None).ok()?;
            Some(Self {
                brush,
                target,
                surface,
                dwrite,
                cache: HashMap::new(),
                cached_bytes: 0,
            })
        }
    }

    fn mask(&mut self, text: &str, font: FontSpec) -> Option<Rc<GlyphMask>> {
        let key = (text.to_owned(), font.key());
        if let Some(hit) = self.cache.get(&key) {
            return Some(Rc::clone(hit));
        }
        let mask = Rc::new(self.rasterize(text, font)?);
        if self.cached_bytes + mask.coverage.len() > CACHE_BYTES {
            self.cache.clear();
            self.cached_bytes = 0;
        }
        self.cached_bytes += mask.coverage.len();
        self.cache.insert(key, Rc::clone(&mask));
        Some(mask)
    }

    fn rasterize(&mut self, text: &str, font: FontSpec) -> Option<GlyphMask> {
        let layout = create_text_layout(&self.dwrite, text, font)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: `metrics` is a live out-pointer for this synchronous call.
        unsafe { layout.GetMetrics(&raw mut metrics) }.ok()?;
        let width =
            (metrics.widthIncludingTrailingWhitespace.ceil() as i32 + 2 * PAD).clamp(1, MAX_WIDTH);
        let height = (metrics.height.ceil() as i32 + 2 * PAD).clamp(1, MAX_HEIGHT);
        if width > self.surface.width || height > self.surface.height {
            self.surface = Surface::new(
                width.max(self.surface.width),
                height.max(self.surface.height),
            )?;
        }
        let rect = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        let stride = self.surface.width as usize * 4;
        let mut coverage = Vec::with_capacity((width * height) as usize);
        // SAFETY: the target is bound to the live DIB, drawing is flushed before the CPU
        // reads it, and every row slice lies inside `surface.width * surface.height * 4`.
        unsafe {
            self.target.BindDC(self.surface.dc, &raw const rect).ok()?;
            self.target.BeginDraw();
            self.target.Clear(None);
            self.target.DrawTextLayout(
                Vector2 {
                    X: PAD as f32,
                    Y: PAD as f32,
                },
                &layout,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            self.target.EndDraw(None, None).ok()?;
            let _ = GdiFlush();
            for y in 0..height as usize {
                let row = std::slice::from_raw_parts(
                    self.surface.bits.add(y * stride),
                    width as usize * 4,
                );
                coverage.extend(row.iter().skip(3).step_by(4));
            }
        }
        Some(GlyphMask {
            width,
            height,
            line_height: metrics.height,
            coverage,
        })
    }
}

thread_local! {
    /// Never dropped by the thread itself: when the main thread runs its destructors,
    /// Direct2D has already shut down, and releasing the objects crashes the process.
    static RASTERIZER: ManuallyDrop<RefCell<Option<GlyphRasterizer>>> =
        const { ManuallyDrop::new(RefCell::new(None)) };
}

/// Frees the glyph cache and the Direct2D objects of the current thread. Painting text
/// again creates them anew. Call it before a thread that painted text ends.
pub fn release_text_resources() {
    let _ = RASTERIZER.try_with(|slot| slot.take());
}

/// Returns the coverage mask for `text`, or `None` when Direct2D is unavailable.
pub(crate) fn glyph_mask(text: &str, font: FontSpec) -> Option<Rc<GlyphMask>> {
    RASTERIZER.with(|cell| {
        let slot = &mut *cell.borrow_mut();
        if slot.is_none() {
            *slot = GlyphRasterizer::new();
        }
        let mask = slot.as_mut()?.mask(text, font);
        if mask.is_none() {
            // A lost target cannot be reused; the next run starts from a fresh one.
            *slot = None;
        }
        mask
    })
}
