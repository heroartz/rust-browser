//! Text measurement, line breaking, ellipsis truncation, and Windows DirectWrite shaping.
//!
//! Avoids hand-coded giant Unicode tables by delegating platform shaping to Windows
//! DirectWrite (`IDWriteFactory` / `IDWriteTextLayout`) while keeping a deterministic
//! software metric shaper for reproducible headless geometry tests.

use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_TEXT_METRICS, DWriteCreateFactory, IDWriteFactory,
};
use windows_core::PCWSTR;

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
}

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
    font_family_utf16: Vec<u16>,
    locale_utf16: Vec<u16>,
}

impl Default for DirectWriteShaper {
    fn default() -> Self {
        Self::new("Segoe UI")
    }
}

impl DirectWriteShaper {
    /// Creates a DirectWrite text shaper targeting `font_family` (falling back safely if unavailable).
    #[must_use]
    pub fn new(font_family: &str) -> Self {
        // SAFETY: `DWriteCreateFactory` is a standard thread-safe Windows COM factory call
        // returning an `IDWriteFactory` with shared process lifetime.
        let factory =
            unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) }.ok();
        let font_family_utf16: Vec<u16> = font_family.encode_utf16().chain(Some(0)).collect();
        let locale_utf16: Vec<u16> = "en-US".encode_utf16().chain(Some(0)).collect();
        Self {
            factory,
            font_family_utf16,
            locale_utf16,
        }
    }

    #[must_use]
    pub const fn is_available(&self) -> bool {
        self.factory.is_some()
    }
}

impl TextShaper for DirectWriteShaper {
    fn measure(&self, text: &str, font_size: f32, font_weight: u16) -> TextMetrics {
        let Some(factory) = &self.factory else {
            return DeterministicTextShaper.measure(text, font_size, font_weight);
        };
        if text.is_empty() {
            return TextMetrics {
                width: 0.0,
                height: font_size * 1.2,
            };
        }
        let text_utf16: Vec<u16> = text.encode_utf16().collect();
        let weight = DWRITE_FONT_WEIGHT(i32::from(font_weight.clamp(100, 950)));

        // SAFETY: All wide-string pointers are null-terminated slices owned by `self`, and
        // `text_utf16` remains valid for the duration of `CreateTextLayout` and `GetMetrics`.
        let measured = unsafe {
            let format = factory.CreateTextFormat(
                PCWSTR(self.font_family_utf16.as_ptr()),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_size.max(1.0),
                PCWSTR(self.locale_utf16.as_ptr()),
            );
            let Ok(format) = format else {
                return DeterministicTextShaper.measure(text, font_size, font_weight);
            };
            let Ok(layout) = factory.CreateTextLayout(&text_utf16, &format, 100_000.0, 100_000.0)
            else {
                return DeterministicTextShaper.measure(text, font_size, font_weight);
            };
            let mut metrics = DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&raw mut metrics).is_ok() {
                Some(TextMetrics {
                    width: metrics.widthIncludingTrailingWhitespace.max(metrics.width),
                    height: metrics.height.max(font_size),
                })
            } else {
                None
            }
        };

        measured.unwrap_or_else(|| DeterministicTextShaper.measure(text, font_size, font_weight))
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
