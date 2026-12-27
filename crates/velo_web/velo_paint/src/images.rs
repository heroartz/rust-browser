//! Pure-Rust PNG, JPEG, and WebP decoding plus a byte-bounded LRU image cache.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;
use thiserror::Error;

/// Decoded 8-bit sRGBA image buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl DecodedImage {
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.rgba.len()
    }

    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return [0, 0, 0, 0];
        }
        let idx = ((y * self.width + x) * 4) as usize;
        [
            self.rgba[idx],
            self.rgba[idx + 1],
            self.rgba[idx + 2],
            self.rgba[idx + 3],
        ]
    }
}

#[derive(Debug, Error)]
pub enum ImageDecodeError {
    #[error("unrecognized or unsupported image format")]
    UnsupportedFormat,
    #[error("PNG decode error: {0}")]
    Png(String),
    #[error("JPEG decode error: {0}")]
    Jpeg(String),
    #[error("WebP decode error: {0}")]
    WebP(String),
}

/// Decodes PNG, JPEG, or WebP bytes into a normalized 8-bit `RGBA` `DecodedImage`.
pub fn decode_image(bytes: &[u8]) -> Result<DecodedImage, ImageDecodeError> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return decode_png(bytes);
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return decode_jpeg(bytes);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return decode_webp(bytes);
    }
    Err(ImageDecodeError::UnsupportedFormat)
}

fn decode_png(bytes: &[u8]) -> Result<DecodedImage, ImageDecodeError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| ImageDecodeError::Png(e.to_string()))?;
    let mut buf = vec![0_u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| ImageDecodeError::Png(e.to_string()))?;
    let raw = &buf[..info.buffer_size()];
    let pixel_count = (info.width as usize) * (info.height as usize);
    let mut rgba = Vec::with_capacity(pixel_count * 4);

    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(raw),
        png::ColorType::Rgb => {
            for px in raw.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in raw.as_chunks::<2>().0 {
                rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in raw {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::Indexed => {
            return Err(ImageDecodeError::Png(String::from(
                "unexpected unexpanded indexed PNG",
            )));
        }
    }

    Ok(DecodedImage {
        width: info.width,
        height: info.height,
        rgba,
    })
}

fn decode_jpeg(bytes: &[u8]) -> Result<DecodedImage, ImageDecodeError> {
    let mut decoder = zune_jpeg::JpegDecoder::new(bytes);
    let pixels = decoder
        .decode()
        .map_err(|e| ImageDecodeError::Jpeg(format!("{e:?}")))?;
    let info = decoder
        .info()
        .ok_or_else(|| ImageDecodeError::Jpeg(String::from("missing JPEG dimensions")))?;
    let width = u32::from(info.width);
    let height = u32::from(info.height);
    let count = (width as usize) * (height as usize);
    let mut rgba = Vec::with_capacity(count * 4);

    if pixels.len() == count * 3 {
        for px in pixels.as_chunks::<3>().0 {
            rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
    } else if pixels.len() == count {
        for &g in &pixels {
            rgba.extend_from_slice(&[g, g, g, 255]);
        }
    } else if pixels.len() == count * 4 {
        rgba = pixels;
    } else {
        return Err(ImageDecodeError::Jpeg(String::from(
            "unexpected decoded JPEG buffer length",
        )));
    }

    Ok(DecodedImage {
        width,
        height,
        rgba,
    })
}

fn decode_webp(bytes: &[u8]) -> Result<DecodedImage, ImageDecodeError> {
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes))
        .map_err(|e| ImageDecodeError::WebP(e.to_string()))?;
    let (width, height) = decoder.dimensions();
    let has_alpha = decoder.has_alpha();
    let buf_len = decoder
        .output_buffer_size()
        .ok_or_else(|| ImageDecodeError::WebP(String::from("overflowing WebP dimensions")))?;
    let mut raw = vec![0_u8; buf_len];
    decoder
        .read_image(&mut raw)
        .map_err(|e| ImageDecodeError::WebP(e.to_string()))?;

    let rgba = if has_alpha {
        raw
    } else {
        let mut out = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for px in raw.as_chunks::<3>().0 {
            out.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
        out
    };

    Ok(DecodedImage {
        width,
        height,
        rgba,
    })
}

#[derive(Debug, Clone)]
struct CacheEntry {
    image: Arc<DecodedImage>,
    last_used: u64,
}

/// Byte-bounded LRU cache for decoded images (prevents unbounded RAM growth on modest hardware).
#[derive(Debug, Clone)]
pub struct ImageCache {
    max_bytes: usize,
    current_bytes: usize,
    tick: u64,
    entries: HashMap<String, CacheEntry>,
}

impl ImageCache {
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            current_bytes: 0,
            tick: 0,
            entries: HashMap::new(),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub const fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    #[must_use]
    pub const fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Retrieves a cached image without mutating LRU order.
    #[must_use]
    pub fn peek(&self, key: &str) -> Option<&Arc<DecodedImage>> {
        self.entries.get(key).map(|e| &e.image)
    }

    /// Retrieves a cached image and marks it as most-recently used.
    pub fn get(&mut self, key: &str) -> Option<Arc<DecodedImage>> {
        self.tick += 1;
        let entry = self.entries.get_mut(key)?;
        entry.last_used = self.tick;
        Some(Arc::clone(&entry.image))
    }

    /// Inserts an image, evicting least-recently-used entries until `current_bytes <= max_bytes`.
    pub fn insert(&mut self, key: impl Into<String>, image: DecodedImage) {
        let key = key.into();
        let new_bytes = image.byte_len();
        if let Some(old) = self.entries.remove(&key) {
            self.current_bytes = self.current_bytes.saturating_sub(old.image.byte_len());
        }
        if new_bytes > self.max_bytes {
            return;
        }
        self.tick += 1;
        self.current_bytes += new_bytes;
        self.entries.insert(
            key,
            CacheEntry {
                image: Arc::new(image),
                last_used: self.tick,
            },
        );
        self.evict_over_budget();
    }

    /// Shrinks the cache budget dynamically (e.g. under `MemoryPressure::Moderate` / `Critical`).
    pub fn set_budget(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
        self.evict_over_budget();
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.current_bytes = 0;
    }

    fn evict_over_budget(&mut self) {
        while self.current_bytes > self.max_bytes && !self.entries.is_empty() {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest
                && let Some(removed) = self.entries.remove(&k)
            {
                self.current_bytes = self.current_bytes.saturating_sub(removed.image.byte_len());
            } else {
                break;
            }
        }
    }
}
