//! Windows Direct2D GPU compositor path (`ID2D1Factory` + `ID2D1HwndRenderTarget`).
//!
//! Renders `DisplayList` primitives directly on the Windows GPU when attached to a live `HWND`.

use crate::display_list::{DisplayList, PaintCommand};
use crate::video::VideoSurfaceRegistry;
use thiserror::Error;
use velo_style::Rgba;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_PROPERTIES, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Factory,
    ID2D1HwndRenderTarget,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;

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
}

impl Default for D2DCompositor {
    fn default() -> Self {
        Self::new()
    }
}

impl D2DCompositor {
    /// Present the complete software frame including text, images and video.
    pub fn present(&self, hwnd: HWND, frame: &crate::Framebuffer) -> Result<(), D2DError> {
        let factory = self.factory.as_ref().ok_or(D2DError::FactoryUnavailable)?;
        let size = D2D_SIZE_U {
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
        let props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: size,
            ..Default::default()
        };
        let bitmap = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_R8G8B8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let fail = |e: windows::core::Error| D2DError::Win32 {
            operation: "present",
            message: e.to_string(),
        };
        // SAFETY: Direct2D copies the validated RGBA buffer synchronously. The caller owns the window.
        unsafe {
            let target = factory
                .CreateHwndRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES::default(), &raw const props)
                .map_err(fail)?;
            let bmp = target
                .CreateBitmap(
                    size,
                    Some(frame.pixels.as_ptr().cast()),
                    stride,
                    &raw const bitmap,
                )
                .map_err(fail)?;
            target.BeginDraw();
            target.DrawBitmap(&bmp, None, 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
            target.EndDraw(None, None).map_err(fail)?;
        }
        Ok(())
    }
    #[must_use]
    pub fn new() -> Self {
        // SAFETY: `D2D1CreateFactory` initializes a standard process-local Direct2D factory.
        let factory =
            unsafe { D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
                .ok();
        Self { factory }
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
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES::default();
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
