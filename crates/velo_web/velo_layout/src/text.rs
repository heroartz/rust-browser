//! Text measurement, line breaking, ellipsis truncation, and Windows DirectWrite shaping.
//!
//! Avoids hand-coded giant Unicode tables by delegating platform shaping to Windows
//! DirectWrite (`IDWriteFactory` / `IDWriteTextLayout`) while keeping a deterministic
//! software metric shaper for reproducible headless geometry tests.

use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_ITALIC,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_TEXT_METRICS, DWriteCreateFactory,
    IDWriteFactory, IDWriteTextLayout,
};
use windows_core::{HSTRING, w};

/// Upper bound on cached run measurements before the shaper starts over.
const MEASURE_CACHE_ENTRIES: usize = 16_384;

/// Generic CSS font family a run resolves to. Web fonts are not downloaded, so an
/// author family maps to the installed Windows face with the same character.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum FontFamily {
    #[default]
    SansSerif,
    Serif,
    Monospace,
}

impl FontFamily {
    /// Resolves a CSS `font-family` list by its first recognisable name.
    #[must_use]
    pub fn from_css(list: &str) -> Self {
        for raw in list.split(',') {
            let name = raw
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .to_ascii_lowercase();
            if name.contains("mono")
                || name.contains("consol")
                || name.contains("courier")
                || name.contains("menlo")
            {
                return Self::Monospace;
            }
            if name.contains("sans") || name.contains("segoe") || name.contains("arial") {
                return Self::SansSerif;
            }
            if name == "serif"
                || name.contains("georgia")
                || name.contains("times")
                || name.contains("garamond")
                || name.contains("cambria")
            {
                return Self::Serif;
            }
        }
        Self::SansSerif
    }

    /// Installed Windows face used for this family.
    #[must_use]
    pub const fn face_name(self) -> &'static str {
        match self {
            Self::SansSerif => "Segoe UI",
            Self::Serif => "Georgia",
            Self::Monospace => "Consolas",
        }
    }
}

/// Font selection for one text run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontSpec {
    pub size: f32,
    pub weight: u16,
    pub family: FontFamily,
    pub italic: bool,
}

impl FontSpec {
    /// Hashable identity (the size is compared bit-for-bit).
    #[must_use]
    pub const fn key(self) -> (u32, u16, FontFamily, bool) {
        (self.size.to_bits(), self.weight, self.family, self.italic)
    }
}

/// Builds the DirectWrite layout used both to measure and to rasterize a run, so the
/// painted glyphs always occupy exactly the box that layout reserved for them.
#[must_use]
pub fn create_text_layout(
    factory: &IDWriteFactory,
    text: &str,
    font: FontSpec,
) -> Option<IDWriteTextLayout> {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let family = HSTRING::from(font.family.face_name());
    // SAFETY: every string outlives the synchronous factory calls, which copy them.
    unsafe {
        let format = factory
            .CreateTextFormat(
                &family,
                None,
                DWRITE_FONT_WEIGHT(i32::from(font.weight.clamp(100, 950))),
                if font.italic {
                    DWRITE_FONT_STYLE_ITALIC
                } else {
                    DWRITE_FONT_STYLE_NORMAL
                },
                DWRITE_FONT_STRETCH_NORMAL,
                font.size.max(1.0),
                w!("en-US"),
            )
            .ok()?;
        factory
            .CreateTextLayout(&utf16, &format, 100_000.0, 100_000.0)
            .ok()
    }
}

/// Measured bounding dimensions of a text fragment in CSS pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TextMetrics {
    pub width: f32,
    pub height: f32,
}

/// A single laid-out inline text line segment.
#[derive(Debug, Clone, PartialEq)]
pub struct LineSegment {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub ellipsized: bool,
}

/// CSS `white-space` handling modes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WhiteSpace {
    #[default]
    Normal,
    NoWrap,
    Pre,
    PreWrap,
}

/// CSS `text-overflow` handling modes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TextOverflow {
    #[default]
    Clip,
    Ellipsis,
}

/// Abstraction over platform or deterministic text measurement.
pub trait TextShaper {
    fn measure(&self, text: &str, font_size: f32, font_weight: u16) -> TextMetrics;

    /// Measures with the full font selection. Metric-only shapers ignore the family.
    fn measure_font(&self, text: &str, font: FontSpec) -> TextMetrics {
        self.measure(text, font.size, font.weight)
    }
}

type MeasureKey = (String, (u32, u16, FontFamily, bool));

/// Deterministic, OS-independent text metric provider for reproducible layout tests.
#[derive(Debug, Clone, Copy, Default)]
pub struct DeterministicTextShaper;

impl TextShaper for DeterministicTextShaper {
    fn measure(&self, text: &str, font_size: f32, font_weight: u16) -> TextMetrics {
        if text.is_empty() {
            return TextMetrics {
                width: 0.0,
                height: font_size * 1.2,
            };
        }
        let bold_scale = if font_weight >= 600 { 1.05 } else { 1.0 };
        let mut width = 0.0_f32;
        for ch in text.chars() {
            let factor = match ch {
                ' ' => 0.30,
                'i' | 'l' | 'I' | '1' | '.' | ',' | ':' | ';' | '!' | '|' => 0.35,
                'm' | 'w' | 'M' | 'W' => 0.80,
                c if c.is_ascii() => 0.56,
                // Emoji and supplementary-plane symbols are roughly square em-width
                c if (c as u32) >= 0x1F000 => 1.05,
                // Non-ASCII Latin/Turkish/Greek/Cyrillic glyphs
                _ => 0.60,
            };
            width += font_size * factor * bold_scale;
        }
        TextMetrics {
            width,
            height: font_size * 1.2,
        }
    }
}

/// Windows-native DirectWrite shaper (`IDWriteFactory` + `IDWriteTextLayout::GetMetrics`).
pub struct DirectWriteShaper {
    factory: Option<IDWriteFactory>,
    cache: RefCell<HashMap<MeasureKey, TextMetrics>>,
}

impl Default for DirectWriteShaper {
    fn default() -> Self {
        Self::new()
    }
}

impl DirectWriteShaper {
    /// Creates a DirectWrite text shaper (falling back to fixed metrics if unavailable).
    #[must_use]
    pub fn new() -> Self {
        // SAFETY: `DWriteCreateFactory` is a standard thread-safe Windows COM factory call
        // returning an `IDWriteFactory` with shared process lifetime.
        let factory =
            unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) }.ok();
        Self {
            factory,
            cache: RefCell::new(HashMap::new()),
        }
    }

    #[must_use]
    pub const fn is_available(&self) -> bool {
        self.factory.is_some()
    }
}

impl TextShaper for DirectWriteShaper {
    fn measure(&self, text: &str, font_size: f32, font_weight: u16) -> TextMetrics {
        self.measure_font(
            text,
            FontSpec {
                size: font_size,
                weight: font_weight,
                family: FontFamily::SansSerif,
                italic: false,
            },
        )
    }

    fn measure_font(&self, text: &str, font: FontSpec) -> TextMetrics {
        let fallback = || DeterministicTextShaper.measure(text, font.size, font.weight);
        if text.is_empty() {
            return fallback();
        }
        let Some(factory) = &self.factory else {
            return fallback();
        };
        let key = (text.to_owned(), font.key());
        if let Some(hit) = self.cache.borrow().get(&key) {
            return *hit;
        }
        let measured = create_text_layout(factory, text, font)
            .and_then(|layout| {
                let mut metrics = DWRITE_TEXT_METRICS::default();
                // SAFETY: `metrics` is a live out-pointer for this synchronous call.
                unsafe { layout.GetMetrics(&raw mut metrics) }.ok()?;
                Some(TextMetrics {
                    width: metrics.widthIncludingTrailingWhitespace.max(metrics.width),
                    height: metrics.height.max(font.size),
                })
            })
            .unwrap_or_else(fallback);
        let mut cache = self.cache.borrow_mut();
        if cache.len() >= MEASURE_CACHE_ENTRIES {
            cache.clear();
        }
        cache.insert(key, measured);
        measured
    }
}

/// Breaks and lays out inline text into `LineSegment`s under `max_width`, `WhiteSpace`,
/// and `TextOverflow::Ellipsis` rules.
#[must_use]
pub fn layout_inline_text(
    raw_text: &str,
    max_width: f32,
    font_size: f32,
    font_weight: u16,
    line_height: f32,
    white_space: WhiteSpace,
    text_overflow: TextOverflow,
    clips_overflow: bool,
    shaper: &dyn TextShaper,
) -> Vec<LineSegment> {
    let lh = line_height.max(font_size);
    let normalized = match white_space {
        WhiteSpace::Normal | WhiteSpace::NoWrap => collapse_whitespace(raw_text),
        WhiteSpace::Pre | WhiteSpace::PreWrap => raw_text.to_owned(),
    };
    if normalized.is_empty() {
        return Vec::new();
    }

    let allow_wrap = matches!(white_space, WhiteSpace::Normal | WhiteSpace::PreWrap);
    let mut lines: Vec<LineSegment> = Vec::new();
    let mut cursor_y = 0.0_f32;

    for hard_line in normalized.split('\n') {
        if !allow_wrap || max_width <= 0.0 {
            let mut text = hard_line.to_owned();
            let mut m = shaper.measure(&text, font_size, font_weight);
            let mut ellipsized = false;

            if text_overflow == TextOverflow::Ellipsis
                && clips_overflow
                && max_width > 0.0
                && m.width > max_width
            {
                text = truncate_with_ellipsis(&text, max_width, font_size, font_weight, shaper);
                m = shaper.measure(&text, font_size, font_weight);
                ellipsized = true;
            }

            lines.push(LineSegment {
                text,
                x: 0.0,
                y: cursor_y,
                width: m.width,
                height: lh.max(m.height),
                ellipsized,
            });
            cursor_y += lh;
            continue;
        }

        // Greedy word wrapping within `max_width`
        let mut current = String::new();
        for word in hard_line.split_inclusive(' ') {
            let candidate = format!("{current}{word}");
            let trimmed_cand = candidate.trim_end();
            let m = shaper.measure(trimmed_cand, font_size, font_weight);
            if !current.is_empty() && m.width > max_width {
                let flushed = current.trim_end().to_owned();
                let fm = shaper.measure(&flushed, font_size, font_weight);
                lines.push(LineSegment {
                    text: flushed,
                    x: 0.0,
                    y: cursor_y,
                    width: fm.width,
                    height: lh.max(fm.height),
                    ellipsized: false,
                });
                cursor_y += lh;
                current.clear();
                current.push_str(word.trim_start());
            } else {
                current = candidate;
            }
        }
        let final_str = current.trim_end().to_owned();
        if !final_str.is_empty() || lines.is_empty() {
            let fm = shaper.measure(&final_str, font_size, font_weight);
            lines.push(LineSegment {
                text: final_str,
                x: 0.0,
                y: cursor_y,
                width: fm.width,
                height: lh.max(fm.height),
                ellipsized: false,
            });
            cursor_y += lh;
        }
    }

    lines
}

fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_ws = false;
    for ch in input.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out.trim().to_owned()
}

fn truncate_with_ellipsis(
    text: &str,
    max_width: f32,
    font_size: f32,
    font_weight: u16,
    shaper: &dyn TextShaper,
) -> String {
    const ELLIPSIS: &str = "...";
    let ell_w = shaper.measure(ELLIPSIS, font_size, font_weight).width;
    if ell_w >= max_width {
        return ELLIPSIS.to_owned();
    }
    let mut end_idx = 0_usize;
    for (idx, ch) in text.char_indices() {
        let next_end = idx + ch.len_utf8();
        let cand = format!("{}{ELLIPSIS}", &text[..next_end]);
        if shaper.measure(&cand, font_size, font_weight).width <= max_width {
            end_idx = next_end;
        } else {
            break;
        }
    }
    format!("{}{ELLIPSIS}", text[..end_idx].trim_end())
}
