//! Compact CSS value parsers & evaluators:
//! - Colors: core named colors, `#hex` (3/4/6/8), `rgb()`/`rgba()`, `hsl()`/`hsla()`
//! - Lengths & Math: `px`/`em`/`rem`/`vw`/`vh`/`%`/`pt`, `calc()`, `min()`, `max()`, `clamp()`
//! - Custom Properties: recursive `var(--name, fallback)` expansion with cycle detection

use crate::syntax::split_top_level;
use std::collections::HashMap;

/// 8-bit sRGBA color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const TRANSPARENT: Self = Self::new(0, 0, 0, 0);
    pub const BLACK: Self = Self::new(0, 0, 0, 255);
    pub const WHITE: Self = Self::new(255, 255, 255, 255);

    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
}

/// Resolution metrics for relative CSS length units (`em`, `rem`, `vw`, `vh`, `%`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LengthContext {
    pub font_size_px: f32,
    pub root_font_size_px: f32,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub percent_base: f32,
}

impl Default for LengthContext {
    fn default() -> Self {
        Self {
            font_size_px: 16.0,
            root_font_size_px: 16.0,
            viewport_width: 1280.0,
            viewport_height: 720.0,
            percent_base: 0.0,
        }
    }
}

/// Splits a property value at top-level whitespace, keeping `rgba(...)` intact.
#[must_use]
pub fn split_value_tokens(raw: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut paren = 0_u32;
    for (idx, ch) in raw.char_indices() {
        match ch {
            '(' => {
                if start.is_none() {
                    start = Some(idx);
                }
                paren += 1;
            }
            ')' => paren = paren.saturating_sub(1),
            c if c.is_ascii_whitespace() && paren == 0 => {
                if let Some(s) = start.take() {
                    out.push(&raw[s..idx]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(idx);
                }
            }
        }
    }
    if let Some(s) = start {
        out.push(&raw[s..]);
    }
    out
}

/// Errors produced when expanding CSS `var(...)` expressions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarError {
    /// Direct or indirect self-reference (`--a: var(--b); --b: var(--a)`).
    Cycle,
    /// Custom property not defined and no fallback provided.
    Missing,
    /// Malformed `var(...)` syntax.
    Syntax,
}

/// Expands all `var(...)` references in `input` with full cycle detection.
pub fn resolve_var_expression<S: std::hash::BuildHasher>(
    input: &str,
    custom_props: &HashMap<String, String, S>,
) -> Result<String, VarError> {
    let mut visiting = Vec::new();
    expand_vars_recursive(input, custom_props, &mut visiting, 0)
}

fn expand_vars_recursive<S: std::hash::BuildHasher>(
    input: &str,
    custom_props: &HashMap<String, String, S>,
    visiting: &mut Vec<String>,
    depth: usize,
) -> Result<String, VarError> {
    const MAX_EXPANSION_DEPTH: usize = 32;
    if depth > MAX_EXPANSION_DEPTH {
        return Err(VarError::Cycle);
    }
    if !input.contains("var(") && !input.contains("VAR(") {
        return Ok(input.to_owned());
    }

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0_usize;

    while i < bytes.len() {
        if input[i..].len() >= 4 && input[i..i + 4].eq_ignore_ascii_case("var(") {
            let content_start = i + 4;
            let Some(close_idx) = find_matching_paren(input, content_start) else {
                return Err(VarError::Syntax);
            };
            let inside = &input[content_start..close_idx];
            let (name_raw, fallback_raw) = split_var_args(inside);
            let prop_name = name_raw.trim();
            if !prop_name.starts_with("--") || prop_name.len() <= 2 {
                return Err(VarError::Syntax);
            }

            if visiting.iter().any(|v| v == prop_name) {
                return Err(VarError::Cycle);
            }

            if let Some(raw_val) = custom_props.get(prop_name) {
                visiting.push(prop_name.to_owned());
                let resolved = expand_vars_recursive(raw_val, custom_props, visiting, depth + 1);
                let _ = visiting.pop();
                match resolved {
                    Ok(val) => out.push_str(&val),
                    Err(VarError::Cycle) => return Err(VarError::Cycle),
                    Err(_) => {
                        if let Some(fb) = fallback_raw {
                            let fb_val = expand_vars_recursive(
                                fb.trim(),
                                custom_props,
                                visiting,
                                depth + 1,
                            )?;
                            out.push_str(&fb_val);
                        } else {
                            return Err(VarError::Missing);
                        }
                    }
                }
            } else if let Some(fb) = fallback_raw {
                let fb_val = expand_vars_recursive(fb.trim(), custom_props, visiting, depth + 1)?;
                out.push_str(&fb_val);
            } else {
                return Err(VarError::Missing);
            }

            i = close_idx + 1;
        } else {
            let ch = input[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
        }
    }

    Ok(out)
}

fn find_matching_paren(s: &str, start_after_open: usize) -> Option<usize> {
    let mut depth = 1_u32;
    let mut quote: Option<char> = None;
    for (rel, ch) in s[start_after_open..].char_indices() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(start_after_open + rel);
                }
            }
            _ => {}
        }
    }
    None
}

fn split_var_args(inside: &str) -> (&str, Option<&str>) {
    let mut paren = 0_u32;
    for (idx, ch) in inside.char_indices() {
        match ch {
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            ',' if paren == 0 => return (&inside[..idx], Some(&inside[idx + 1..])),
            _ => {}
        }
    }
    (inside, None)
}

/// Parses CSS colors: basic core named colors, `#hex` (3/4/6/8), `rgb()`/`rgba()`, `hsl()`/`hsla()`.
#[must_use]
pub fn parse_color(raw: &str, current_color: Option<Rgba>) -> Option<Rgba> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if lower == "transparent" {
        return Some(Rgba::TRANSPARENT);
    }
    if lower == "currentcolor" {
        return current_color;
    }
    if let Some(hex) = lower.strip_prefix('#') {
        return parse_hex_color(hex);
    }
    if let Some(inner) = strip_func(&lower, "rgb").or_else(|| strip_func(&lower, "rgba")) {
        return parse_rgb_func(inner);
    }
    if let Some(inner) = strip_func(&lower, "hsl").or_else(|| strip_func(&lower, "hsla")) {
        return parse_hsl_func(inner);
    }
    // Pages are painted on a light canvas, so the light half applies.
    if let Some(inner) = strip_func(&lower, "light-dark") {
        return parse_color(inner.split(',').next()?, current_color);
    }
    parse_basic_named_color(&lower)
}

fn parse_basic_named_color(name: &str) -> Option<Rgba> {
    match name {
        "black" => Some(Rgba::new(0, 0, 0, 255)),
        "white" => Some(Rgba::new(255, 255, 255, 255)),
        "red" => Some(Rgba::new(255, 0, 0, 255)),
        "green" => Some(Rgba::new(0, 128, 0, 255)),
        "blue" => Some(Rgba::new(0, 0, 255, 255)),
        "yellow" => Some(Rgba::new(255, 255, 0, 255)),
        "cyan" | "aqua" => Some(Rgba::new(0, 255, 255, 255)),
        "magenta" | "fuchsia" => Some(Rgba::new(255, 0, 255, 255)),
        "gray" | "grey" => Some(Rgba::new(128, 128, 128, 255)),
        "silver" => Some(Rgba::new(192, 192, 192, 255)),
        "maroon" => Some(Rgba::new(128, 0, 0, 255)),
        "olive" => Some(Rgba::new(128, 128, 0, 255)),
        "lime" => Some(Rgba::new(0, 255, 0, 255)),
        "teal" => Some(Rgba::new(0, 128, 128, 255)),
        "navy" => Some(Rgba::new(0, 0, 128, 255)),
        "purple" => Some(Rgba::new(128, 0, 128, 255)),
        "orange" => Some(Rgba::new(255, 165, 0, 255)),
        "rebeccapurple" => Some(Rgba::new(102, 51, 153, 255)),
        _ => None,
    }
}

fn parse_hex_color(hex: &str) -> Option<Rgba> {
    let b = hex.as_bytes();
    match b.len() {
        3 => Some(Rgba::new(
            hex_nibble(b[0])? * 17,
            hex_nibble(b[1])? * 17,
            hex_nibble(b[2])? * 17,
            255,
        )),
        4 => Some(Rgba::new(
            hex_nibble(b[0])? * 17,
            hex_nibble(b[1])? * 17,
            hex_nibble(b[2])? * 17,
            hex_nibble(b[3])? * 17,
        )),
        6 => Some(Rgba::new(
            u8::from_str_radix(&hex[0..2], 16).ok()?,
            u8::from_str_radix(&hex[2..4], 16).ok()?,
            u8::from_str_radix(&hex[4..6], 16).ok()?,
            255,
        )),
        8 => Some(Rgba::new(
            u8::from_str_radix(&hex[0..2], 16).ok()?,
            u8::from_str_radix(&hex[2..4], 16).ok()?,
            u8::from_str_radix(&hex[4..6], 16).ok()?,
            u8::from_str_radix(&hex[6..8], 16).ok()?,
        )),
        _ => None,
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn split_color_args(inner: &str) -> (Vec<&str>, Option<&str>) {
    if inner.contains(',') {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() == 4 {
            return (parts[..3].to_vec(), Some(parts[3]));
        }
        return (parts, None);
    }
    if let Some((rgb_part, alpha_part)) = inner.split_once('/') {
        let channels: Vec<&str> = rgb_part.split_ascii_whitespace().collect();
        return (channels, Some(alpha_part.trim()));
    }
    (inner.split_ascii_whitespace().collect(), None)
}

fn parse_rgb_func(inner: &str) -> Option<Rgba> {
    let (channels, alpha) = split_color_args(inner);
    if channels.len() != 3 {
        return None;
    }
    let r = parse_rgb_channel(channels[0])?;
    let g = parse_rgb_channel(channels[1])?;
    let b = parse_rgb_channel(channels[2])?;
    let a = match alpha {
        Some(a_str) => parse_alpha(a_str)?,
        None => 255,
    };
    Some(Rgba::new(r, g, b, a))
}

fn parse_rgb_channel(s: &str) -> Option<u8> {
    if let Some(pct) = s.strip_suffix('%') {
        let v = pct.parse::<f32>().ok()?;
        return Some((v.clamp(0.0, 100.0) * 2.55).round() as u8);
    }
    let v = s.parse::<f32>().ok()?;
    Some(v.clamp(0.0, 255.0).round() as u8)
}

fn parse_alpha(s: &str) -> Option<u8> {
    if let Some(pct) = s.strip_suffix('%') {
        let v = pct.parse::<f32>().ok()?;
        return Some((v.clamp(0.0, 100.0) * 2.55).round() as u8);
    }
    let v = s.parse::<f32>().ok()?;
    Some((v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn parse_hsl_func(inner: &str) -> Option<Rgba> {
    let (channels, alpha) = split_color_args(inner);
    if channels.len() != 3 {
        return None;
    }
    let h_raw = channels[0]
        .strip_suffix("deg")
        .unwrap_or(channels[0])
        .parse::<f32>()
        .ok()?;
    let s_pct = channels[1].strip_suffix('%')?.parse::<f32>().ok()?;
    let l_pct = channels[2].strip_suffix('%')?.parse::<f32>().ok()?;
    let alpha_u8 = match alpha {
        Some(a_str) => parse_alpha(a_str)?,
        None => 255,
    };

    let hue = h_raw.rem_euclid(360.0) / 360.0;
    let sat = s_pct.clamp(0.0, 100.0) / 100.0;
    let light = l_pct.clamp(0.0, 100.0) / 100.0;

    let (red, green, blue) = if sat == 0.0 {
        (light, light, light)
    } else {
        let upper = if light < 0.5 {
            light * (1.0 + sat)
        } else {
            light + sat - light * sat
        };
        let lower = 2.0 * light - upper;
        (
            hue_to_rgb(lower, upper, hue + 1.0 / 3.0),
            hue_to_rgb(lower, upper, hue),
            hue_to_rgb(lower, upper, hue - 1.0 / 3.0),
        )
    };
    Some(Rgba::new(
        (red * 255.0).round() as u8,
        (green * 255.0).round() as u8,
        (blue * 255.0).round() as u8,
        alpha_u8,
    ))
}

fn hue_to_rgb(p: f32, q: f32, mut t: f32) -> f32 {
    if t < 0.0 {
        t += 1.0;
    }
    if t > 1.0 {
        t -= 1.0;
    }
    if t < 1.0 / 6.0 {
        return p + (q - p) * 6.0 * t;
    }
    if t < 0.5 {
        return q;
    }
    if t < 2.0 / 3.0 {
        return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
    }
    p
}

fn strip_func<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(name)?;
    let rest = rest.strip_prefix('(')?;
    rest.strip_suffix(')')
}

/// Evaluates a CSS length or math expression (`calc()`, `min()`, `max()`, `clamp()`) to pixels.
#[must_use]
pub fn eval_length_px(raw: &str, ctx: LengthContext) -> Option<f32> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if let Some(inner) = strip_func(&lower, "calc") {
        return eval_math_expr(inner, ctx);
    }
    if let Some(inner) = strip_func(&lower, "min") {
        let mut best: Option<f32> = None;
        for arg in split_top_level(inner, ',') {
            let v = eval_math_expr(arg, ctx)?;
            best = Some(best.map_or(v, |b| b.min(v)));
        }
        return best;
    }
    if let Some(inner) = strip_func(&lower, "max") {
        let mut best: Option<f32> = None;
        for arg in split_top_level(inner, ',') {
            let v = eval_math_expr(arg, ctx)?;
            best = Some(best.map_or(v, |b| b.max(v)));
        }
        return best;
    }
    if let Some(inner) = strip_func(&lower, "clamp") {
        let args = split_top_level(inner, ',');
        if args.len() != 3 {
            return None;
        }
        let lo = eval_math_expr(args[0], ctx)?;
        let pref = eval_math_expr(args[1], ctx)?;
        let hi = eval_math_expr(args[2], ctx)?;
        return Some(pref.min(hi).max(lo));
    }
    parse_atomic_length(&lower, ctx)
}

fn parse_atomic_length(s: &str, ctx: LengthContext) -> Option<f32> {
    if s == "0" {
        return Some(0.0);
    }
    if let Some(n) = s.strip_suffix("px") {
        return n.parse::<f32>().ok();
    }
    if let Some(n) = s.strip_suffix("rem") {
        return n.parse::<f32>().ok().map(|v| v * ctx.root_font_size_px);
    }
    if let Some(n) = s.strip_suffix("em") {
        return n.parse::<f32>().ok().map(|v| v * ctx.font_size_px);
    }
    if let Some(n) = s.strip_suffix("vw") {
        return n
            .parse::<f32>()
            .ok()
            .map(|v| v * ctx.viewport_width / 100.0);
    }
    if let Some(n) = s.strip_suffix("vh") {
        return n
            .parse::<f32>()
            .ok()
            .map(|v| v * ctx.viewport_height / 100.0);
    }
    if let Some(n) = s.strip_suffix("pt") {
        return n.parse::<f32>().ok().map(|v| v * (4.0 / 3.0));
    }
    if let Some(n) = s.strip_suffix('%') {
        return n.parse::<f32>().ok().map(|v| v * ctx.percent_base / 100.0);
    }
    s.parse::<f32>().ok()
}

struct MathParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    ctx: LengthContext,
}

fn eval_math_expr(expr: &str, ctx: LengthContext) -> Option<f32> {
    let mut parser = MathParser {
        src: expr,
        bytes: expr.as_bytes(),
        pos: 0,
        ctx,
    };
    let val = parser.parse_add_sub()?;
    parser.skip_ws();
    (parser.pos == parser.bytes.len() && val.is_finite()).then_some(val)
}

impl MathParser<'_> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn parse_add_sub(&mut self) -> Option<f32> {
        let mut lhs = self.parse_mul_div()?;
        loop {
            self.skip_ws();
            let Some(&b) = self.bytes.get(self.pos) else {
                break;
            };
            if b == b'+' {
                self.pos += 1;
                lhs += self.parse_mul_div()?;
            } else if b == b'-' {
                self.pos += 1;
                lhs -= self.parse_mul_div()?;
            } else {
                break;
            }
        }
        Some(lhs)
    }

    fn parse_mul_div(&mut self) -> Option<f32> {
        let mut lhs = self.parse_unary()?;
        loop {
            self.skip_ws();
            let Some(&b) = self.bytes.get(self.pos) else {
                break;
            };
            if b == b'*' {
                self.pos += 1;
                lhs *= self.parse_unary()?;
            } else if b == b'/' {
                self.pos += 1;
                let rhs = self.parse_unary()?;
                if rhs == 0.0 {
                    return None;
                }
                lhs /= rhs;
            } else {
                break;
            }
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<f32> {
        self.skip_ws();
        match self.bytes.get(self.pos).copied() {
            Some(b'+') => {
                self.pos += 1;
                self.parse_unary()
            }
            Some(b'-') => {
                self.pos += 1;
                self.parse_unary().map(|v| -v)
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Option<f32> {
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'(') {
            self.pos += 1;
            let v = self.parse_add_sub()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b')') {
                return None;
            }
            self.pos += 1;
            return Some(v);
        }

        // Nested math function (`calc(...)`, `min(...)`, `max(...)`, `clamp(...)`)
        let rest = &self.src[self.pos..];
        for fname in ["calc", "min", "max", "clamp"] {
            if rest.len() > fname.len()
                && rest[..fname.len()].eq_ignore_ascii_case(fname)
                && rest.as_bytes().get(fname.len()) == Some(&b'(')
            {
                let open_after = self.pos + fname.len() + 1;
                let close = find_matching_paren(self.src, open_after)?;
                let full_call = &self.src[self.pos..=close];
                self.pos = close + 1;
                return eval_length_px(full_call, self.ctx);
            }
        }

        let start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_alphanumeric() || b == b'.' || b == b'%' {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return None;
        }
        parse_atomic_length(&self.src[start..self.pos], self.ctx)
    }
}
