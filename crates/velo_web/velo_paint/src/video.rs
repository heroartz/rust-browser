//! Zero-copy video frame surface registry (`VideoSurfaceHandle`, `VideoFrameSurface`,
//! `VideoSurfaceRegistry`) supporting both RGBA8 and NV12 (BT.709 YUV 4:2:0) video planes
//! as well as optional Win32 DXGI shared surface handles.

use std::collections::HashMap;
use velo_style::Rgba;

/// Opaque handle referencing a live `<video>` compositor surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VideoSurfaceHandle(pub u64);

/// Pixel layout of a video surface frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoPixelFormat {
    Rgba8,
    Nv12,
}

/// Decoded video frame surface bound to a `VideoSurfaceHandle`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrameSurface {
    pub width: u32,
    pub height: u32,
    pub format: VideoPixelFormat,
    /// Tightly packed RGBA8 (`w*h*4`) or NV12 (`w*h` Y plane + `w*h/2` interleaved UV plane).
    pub data: Vec<u8>,
    /// Optional Win32 DXGI shared handle for zero-copy D3D11/Direct2D presentation.
    pub dxgi_handle: Option<usize>,
    /// Monotonically incremented revision number used by `DamageTracker` for dirty-rect diffs.
    pub frame_seq: u64,
}

impl VideoFrameSurface {
    /// Samples pixel `(sx, sy)` as `Rgba` from either RGBA8 or NV12 (BT.709) backing planes.
    #[must_use]
    pub fn sample_rgba(&self, sx: u32, sy: u32) -> Rgba {
        if self.width == 0 || self.height == 0 {
            return Rgba::BLACK;
        }
        let px = sx.min(self.width - 1) as usize;
        let py = sy.min(self.height - 1) as usize;
        match self.format {
            VideoPixelFormat::Rgba8 => {
                let idx = (py * self.width as usize + px) * 4;
                if idx + 3 < self.data.len() {
                    Rgba::new(
                        self.data[idx],
                        self.data[idx + 1],
                        self.data[idx + 2],
                        self.data[idx + 3],
                    )
                } else {
                    Rgba::BLACK
                }
            }
            VideoPixelFormat::Nv12 => {
                let width = self.width as usize;
                let height = self.height as usize;
                let y_plane_len = width * height;
                let y_idx = py * width + px;
                let uv_idx = y_plane_len + (py / 2) * width + (px & !1);
                if y_idx >= self.data.len() || uv_idx + 1 >= self.data.len() {
                    return Rgba::BLACK;
                }
                let y_val = f32::from(self.data[y_idx]);
                let u_val = f32::from(self.data[uv_idx]) - 128.0;
                let v_val = f32::from(self.data[uv_idx + 1]) - 128.0;

                // Full-range / BT.709 YUV -> RGB
                let red = (y_val + 1.5748 * v_val).clamp(0.0, 255.0).round() as u8;
                let green = (y_val - 0.1873 * u_val - 0.4681 * v_val)
                    .clamp(0.0, 255.0)
                    .round() as u8;
                let blue = (y_val + 1.8556 * u_val).clamp(0.0, 255.0).round() as u8;
                Rgba::new(red, green, blue, 255)
            }
        }
    }

    /// Converts the surface into tightly packed RGBA8 pixels (for Direct2D bitmap upload).
    #[must_use]
    pub fn to_rgba_bytes(&self) -> Vec<u8> {
        if self.format == VideoPixelFormat::Rgba8 {
            return self.data.clone();
        }
        let mut out = Vec::with_capacity((self.width as usize) * (self.height as usize) * 4);
        for sy in 0..self.height {
            for sx in 0..self.width {
                let c = self.sample_rgba(sx, sy);
                out.extend_from_slice(&[c.r, c.g, c.b, c.a]);
            }
        }
        out
    }
}

/// Registry holding active `<video>` frame surfaces keyed by `VideoSurfaceHandle`.
#[derive(Debug, Default, Clone)]
pub struct VideoSurfaceRegistry {
    surfaces: HashMap<VideoSurfaceHandle, VideoFrameSurface>,
}

impl VideoSurfaceRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn upsert(&mut self, handle: VideoSurfaceHandle, surface: VideoFrameSurface) {
        self.surfaces.insert(handle, surface);
    }

    #[must_use]
    pub fn get(&self, handle: VideoSurfaceHandle) -> Option<&VideoFrameSurface> {
        self.surfaces.get(&handle)
    }

    pub fn remove(&mut self, handle: VideoSurfaceHandle) {
        self.surfaces.remove(&handle);
    }

    pub fn clear(&mut self) {
        self.surfaces.clear();
    }
}
