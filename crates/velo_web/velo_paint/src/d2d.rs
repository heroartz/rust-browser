//! Windows Direct2D GPU compositor path (`ID2D1Factory` + `ID2D1HwndRenderTarget`).
//!
//! Renders `DisplayList` primitives directly on the Windows GPU when attached to a live `HWND`.

use crate::display_list::{DisplayList, PaintCommand};
use crate::video::VideoSurfaceRegistry;
use std::cell::RefCell;
use thiserror::Error;
use velo_style::Rgba;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED,
    D2D1_ALPHA_MODE_UNKNOWN, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_BITMAP_PROPERTIES,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

#[derive(Debug, Error)]
pub enum D2DError {
    #[error("Direct2D factory unavailable on this host")]
    FactoryUnavailable,
    #[error("Direct2D operation `{operation}` failed: {message}")]
    Win32 {
        operation: &'static str,
        message: String,
    },
}

/// Hardware-accelerated Windows Direct2D compositor backed by `ID2D1Factory`.
pub struct D2DCompositor {
    factory: Option<ID2D1Factory>,
    cached: RefCell<Option<CachedTarget>>,
}

/// Window target and frame bitmap kept between presents of the same window.
struct CachedTarget {
    hwnd: HWND,
    target: ID2D1HwndRenderTarget,
    size: D2D_SIZE_U,
    bitmap: Option<(ID2D1Bitmap, D2D_SIZE_U)>,
}

/// One Direct2D unit is one physical pixel. The default follows the system DPI, which
/// stretched frames on scaled displays.
static PIXEL_TARGET: D2D1_RENDER_TARGET_PROPERTIES = D2D1_RENDER_TARGET_PROPERTIES {
    r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
    pixelFormat: D2D1_PIXEL_FORMAT {
        format: DXGI_FORMAT_UNKNOWN,
        alphaMode: D2D1_ALPHA_MODE_UNKNOWN,
    },
    dpiX: 96.0,
    dpiY: 96.0,
    usage: D2D1_RENDER_TARGET_USAGE_NONE,
    minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
};

impl Default for D2DCompositor {
    fn default() -> Self {
        Self::new()
    }
}

fn win32(operation: &'static str) -> impl Fn(windows::core::Error) -> D2DError {
    move |e| D2DError::Win32 {
        operation,
        message: e.to_string(),
    }
}

impl D2DCompositor {
    /// Presents a finished software frame one-to-one, covering the whole client area.
    ///
    /// While the window is larger than the frame (mid-resize), the frame's own corner
    /// colour fills the rest, so no foreign strip shows at the right or bottom edge.
    pub fn present(&self, hwnd: HWND, frame: &crate::Framebuffer) -> Result<(), D2DError> {
        let mut client = RECT::default();
        // SAFETY: the caller owns `hwnd`; `client` is a valid out-pointer.
        unsafe { GetClientRect(hwnd, &raw mut client) }.map_err(win32("GetClientRect"))?;
        let size = D2D_SIZE_U {
            width: u32::try_from(client.right).unwrap_or(0).max(1),
            height: u32::try_from(client.bottom).unwrap_or(0).max(1),
        };
        let first = self.present_once(hwnd, size, frame);
        if first.is_ok() {
            return first;
        }
        // The device was lost: rebuild everything once.
        self.release();
        self.present_once(hwnd, size, frame)
    }

    /// Frees the window target, for example while its window is hidden.
    pub fn release(&self) {
        *self.cached.borrow_mut() = None;
    }

    fn present_once(
        &self,
        hwnd: HWND,
        size: D2D_SIZE_U,
        frame: &crate::Framebuffer,
    ) -> Result<(), D2DError> {
        let factory = self.factory.as_ref().ok_or(D2DError::FactoryUnavailable)?;
        let frame_size = D2D_SIZE_U {
            width: frame.width,
            height: frame.height,
        };
        let stride = frame
            .width
            .checked_mul(4)
            .ok_or(D2DError::FactoryUnavailable)?;
        if frame.pixels.len() != stride as usize * frame.height as usize
            || stride == 0
            || frame.height == 0
        {
            return Err(D2DError::Win32 {
                operation: "present",
                message: "invalid frame".into(),
            });
        }
        let mut slot = self.cached.borrow_mut();
        if slot.as_ref().is_some_and(|c| c.hwnd != hwnd) {
            *slot = None;
        }
        // SAFETY: Direct2D copies the validated RGBA buffer synchronously. The caller owns
        // the window, and every COM interface here stays on its thread.
        unsafe {
            let cached = if let Some(cached) = slot.as_mut() {
                if cached.size != size {
                    cached
                        .target
                        .Resize(&raw const size)
                        .map_err(win32("Resize"))?;
                    cached.size = size;
                }
                cached
            } else {
                let window = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd,
                    pixelSize: size,
                    ..Default::default()
                };
                let target = factory
                    .CreateHwndRenderTarget(&raw const PIXEL_TARGET, &raw const window)
                    .map_err(win32("CreateHwndRenderTarget"))?;
                slot.insert(CachedTarget {
                    hwnd,
                    target,
                    size,
                    bitmap: None,
                })
            };
            let pixels = frame.pixels.as_ptr().cast();
            let bitmap = match &cached.bitmap {
                Some((bitmap, old)) if *old == frame_size => {
                    bitmap
                        .CopyFromMemory(None, pixels, stride)
                        .map_err(win32("CopyFromMemory"))?;
                    bitmap.clone()
                }
                _ => {
                    let properties = D2D1_BITMAP_PROPERTIES {
                        pixelFormat: D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_R8G8B8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_IGNORE,
                        },
                        dpiX: 96.0,
                        dpiY: 96.0,
                    };
                    let bitmap = cached
                        .target
                        .CreateBitmap(frame_size, Some(pixels), stride, &raw const properties)
                        .map_err(win32("CreateBitmap"))?;
                    cached.bitmap = Some((bitmap.clone(), frame_size));
                    bitmap
                }
            };
            let [r, g, b, a] = frame.pixel(frame.width - 1, frame.height - 1);
            let area = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: frame.width as f32,
                bottom: frame.height as f32,
            };
            cached.target.BeginDraw();
            cached
                .target
                .Clear(Some(&to_d2d_color(Rgba::new(r, g, b, a), 1.0)));
            cached.target.DrawBitmap(
                &bitmap,
                Some(&raw const area),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                None,
            );
            cached
                .target
                .EndDraw(None, None)
                .map_err(win32("EndDraw"))?;
        }
        Ok(())
    }

    #[must_use]
    pub fn new() -> Self {
        // SAFETY: `D2D1CreateFactory` initializes a standard process-local Direct2D factory.
        let factory =
            unsafe { D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
                .ok();
        Self {
            factory,
            cached: RefCell::new(None),
        }
    }

    #[must_use]
    pub const fn is_available(&self) -> bool {
        self.factory.is_some()
    }

    /// Renders `list` directly into `hwnd` via a Direct2D `ID2D1HwndRenderTarget`.
    pub fn render_to_hwnd(
        &self,
        hwnd: HWND,
        width: u32,
        height: u32,
        list: &DisplayList,
        clear: Rgba,
    ) -> Result<(), D2DError> {
        let empty = VideoSurfaceRegistry::new();
        self.render_to_hwnd_with_video(hwnd, width, height, list, &empty, clear)
    }

    /// Renders `list` including live video surfaces into `hwnd` via Direct2D.
    pub fn render_to_hwnd_with_video(
        &self,
        hwnd: HWND,
        width: u32,
        height: u32,
        list: &DisplayList,
        videos: &VideoSurfaceRegistry,
        clear: Rgba,
    ) -> Result<(), D2DError> {
        let factory = self.factory.as_ref().ok_or(D2DError::FactoryUnavailable)?;
        let rt_props = PIXEL_TARGET;
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U {
                width: width.max(1),
                height: height.max(1),
            },
            ..Default::default()
        };

        // SAFETY: `hwnd` is supplied by the host window owner and `factory` is a valid COM interface.
        unsafe {
            let target: ID2D1HwndRenderTarget = factory
                .CreateHwndRenderTarget(&raw const rt_props, &raw const hwnd_props)
                .map_err(|e| D2DError::Win32 {
                    operation: "CreateHwndRenderTarget",
                    message: e.to_string(),
                })?;

            target.BeginDraw();
            target.Clear(Some(&to_d2d_color(clear, 1.0)));

            let mut opacity_stack = vec![1.0_f32];
            for cmd in &list.commands {
                let op = opacity_stack.last().copied().unwrap_or(1.0);
                match cmd {
                    PaintCommand::PushOpacity(o) => {
                        opacity_stack.push((op * o).clamp(0.0, 1.0));
                    }
                    PaintCommand::PopOpacity => {
                        if opacity_stack.len() > 1 {
                            let _ = opacity_stack.pop();
                        }
                    }
                    PaintCommand::PushClip(r) => {
                        target.PushAxisAlignedClip(
                            &to_d2d_rect(*r),
                            D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                        );
                    }
                    PaintCommand::PopClip => {
                        target.PopAxisAlignedClip();
                    }
                    PaintCommand::FillRect { rect, color } => {
                        if let Ok(brush) =
                            target.CreateSolidColorBrush(&to_d2d_color(*color, op), None)
                        {
                            target.FillRectangle(&to_d2d_rect(*rect), &brush);
                        }
                    }
                    PaintCommand::FillRoundedRect {
                        rect,
                        radius,
                        color,
                    } => {
                        if let Ok(brush) =
                            target.CreateSolidColorBrush(&to_d2d_color(*color, op), None)
                        {
                            let rr = D2D1_ROUNDED_RECT {
                                rect: to_d2d_rect(*rect),
                                radiusX: *radius,
                                radiusY: *radius,
                            };
                            target.FillRoundedRectangle(&raw const rr, &brush);
                        }
                    }
                    PaintCommand::StrokeBorder {
                        rect,
                        widths,
                        radius,
                        color,
                    } => {
                        let stroke = widths[0].max(widths[1]).max(widths[2]).max(widths[3]);
                        if stroke > 0.0
                            && let Ok(brush) =
                                target.CreateSolidColorBrush(&to_d2d_color(*color, op), None)
                        {
                            let rr = D2D1_ROUNDED_RECT {
                                rect: to_d2d_rect(*rect),
                                radiusX: *radius,
                                radiusY: *radius,
                            };
                            target.DrawRoundedRectangle(&raw const rr, &brush, stroke, None);
                        }
                    }
                    PaintCommand::DrawVideoFrame { rect, surface, .. } => {
                        if let Some(frame) = videos.get(*surface)
                            && frame.width > 0
                            && frame.height > 0
                        {
                            let rgba = frame.to_rgba_bytes();
                            let bmp_props = D2D1_BITMAP_PROPERTIES {
                                pixelFormat: D2D1_PIXEL_FORMAT {
                                    format: DXGI_FORMAT_R8G8B8A8_UNORM,
                                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                                },
                                dpiX: 96.0,
                                dpiY: 96.0,
                            };
                            let sz = D2D_SIZE_U {
                                width: frame.width,
                                height: frame.height,
                            };
                            if let Ok(bmp) = target.CreateBitmap(
                                sz,
                                Some(rgba.as_ptr().cast()),
                                frame.width * 4,
                                &raw const bmp_props,
                            ) {
                                let dst = to_d2d_rect(*rect);
                                target.DrawBitmap(
                                    &bmp,
                                    Some(&raw const dst),
                                    op,
                                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                    None,
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }

            target.EndDraw(None, None).map_err(|e| D2DError::Win32 {
                operation: "EndDraw",
                message: e.to_string(),
            })?;
        }

        Ok(())
    }
}

fn to_d2d_color(c: Rgba, opacity: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: f32::from(c.r) / 255.0,
        g: f32::from(c.g) / 255.0,
        b: f32::from(c.b) / 255.0,
        a: (f32::from(c.a) / 255.0) * opacity.clamp(0.0, 1.0),
    }
}

fn to_d2d_rect(r: velo_layout::Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x,
        top: r.y,
        right: r.right(),
        bottom: r.bottom(),
    }
}
