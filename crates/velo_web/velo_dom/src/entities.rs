//! Compact HTML character-reference decoder supporting core named entities,
//! decimal/hex numeric references (with Windows-1252 C1 & surrogate sanitization),
//! and a pluggable `EntityResolver` hook for external full entity tables.

/// Optional external table provider for extended named character references.
pub trait EntityResolver {
    fn lookup_named(&self, name: &str) -> Option<&str>;
}

/// Decodes HTML character references using the compact built-in core table.
#[must_use]
pub fn decode_entities(input: &str, in_attribute: bool) -> String {
    decode_entities_with(input, in_attribute, None)
}

/// Decodes HTML character references with an optional external `EntityResolver` fallback.
#[must_use]
pub fn decode_entities_with(
    input: &str,
    in_attribute: bool,
    extra: Option<&dyn EntityResolver>,
) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0_usize;

    while i < bytes.len() {
        if bytes[i] != b'&' {
            let ch = input[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }

        if let Some((decoded, consumed)) = parse_entity_at(&input[i..], in_attribute, extra) {
            out.push_str(&decoded);
            i += consumed;
        } else {
            out.push('&');
            i += 1;
        }
    }
    out
}

fn parse_entity_at(
    slice: &str,
    in_attribute: bool,
    extra: Option<&dyn EntityResolver>,
) -> Option<(String, usize)> {
    let rest = slice.strip_prefix('&')?;
    if let Some(num_rest) = rest.strip_prefix('#') {
        return parse_numeric_entity(num_rest);
    }

    // Named reference: scan up to `;` (max 32 ASCII alphanumeric chars)
    let mut end = 0_usize;
    for b in rest.bytes().take(32) {
        if b == b';' {
            let name = &rest[..end];
            if let Some(val) =
                lookup_named_entity(name).or_else(|| extra.and_then(|e| e.lookup_named(name)))
            {
                return Some((val.to_owned(), 1 + end + 1));
            }
            return None;
        }
        if b.is_ascii_alphanumeric() {
            end += 1;
        } else {
            break;
        }
    }

    // Legacy named entities without trailing semicolon (when not followed by `=` or alnum in attr)
    if end > 0 {
        let next_byte = rest.as_bytes().get(end).copied();
        if !(in_attribute
            && matches!(
                next_byte,
                Some(b'=' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z')
            ))
        {
            let name = &rest[..end];
            if let Some(val) = lookup_legacy_no_semi(name) {
                return Some((val.to_owned(), 1 + end));
            }
        }
    }

    None
}

fn parse_numeric_entity(num_rest: &str) -> Option<(String, usize)> {
    let (is_hex, digits_str, prefix_len) = if let Some(h) = num_rest
        .strip_prefix('x')
        .or_else(|| num_rest.strip_prefix('X'))
    {
        (true, h, 3_usize) // "&#x"
    } else {
        (false, num_rest, 2_usize) // "&#"
    };

    let mut len = 0_usize;
    for b in digits_str.bytes() {
        let valid = if is_hex {
            b.is_ascii_hexdigit()
        } else {
            b.is_ascii_digit()
        };
        if valid {
            len += 1;
        } else {
            break;
        }
    }
    if len == 0 {
        return None;
    }

    let raw_digits = &digits_str[..len];
    let has_semi = digits_str.as_bytes().get(len) == Some(&b';');
    let consumed = prefix_len + len + usize::from(has_semi);

    let radix = if is_hex { 16 } else { 10 };
    let code = u32::from_str_radix(raw_digits, radix).unwrap_or(0xFFFD);
    let ch = sanitize_numeric_codepoint(code);
    Some((ch.to_string(), consumed))
}

/// WHATWG §13.2.5.80 numeric character reference end state replacement table.
fn sanitize_numeric_codepoint(code: u32) -> char {
    match code {
        0x00 | 0xD800..=0xDFFF | 0x0011_0000.. => '\u{FFFD}',
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        other => char::from_u32(other).unwrap_or('\u{FFFD}'),
    }
}

fn lookup_legacy_no_semi(name: &str) -> Option<&'static str> {
    match name {
        "amp" | "AMP" => Some("&"),
        "lt" | "LT" => Some("<"),
        "gt" | "GT" => Some(">"),
        "quot" | "QUOT" => Some("\""),
        "nbsp" => Some("\u{00A0}"),
        "copy" | "COPY" => Some("\u{00A9}"),
        "reg" | "REG" => Some("\u{00AE}"),
        _ => None,
    }
}

fn lookup_named_entity(name: &str) -> Option<&'static str> {
    if let Some(v) = lookup_legacy_no_semi(name) {
        return Some(v);
    }
    match name {
        "apos" => Some("'"),
        "cent" => Some("\u{00A2}"),
        "pound" => Some("\u{00A3}"),
        "yen" => Some("\u{00A5}"),
        "euro" => Some("\u{20AC}"),
        "sect" => Some("\u{00A7}"),
        "deg" => Some("\u{00B0}"),
        "plusmn" => Some("\u{00B1}"),
        "middot" => Some("\u{00B7}"),
        "laquo" => Some("\u{00AB}"),
        "raquo" => Some("\u{00BB}"),
        "times" => Some("\u{00D7}"),
        "divide" => Some("\u{00F7}"),
        "ndash" => Some("\u{2013}"),
        "mdash" => Some("\u{2014}"),
        "lsquo" => Some("\u{2018}"),
        "rsquo" => Some("\u{2019}"),
        "ldquo" => Some("\u{201C}"),
        "rdquo" => Some("\u{201D}"),
        "bull" => Some("\u{2022}"),
        "hellip" => Some("\u{2026}"),
        "trade" => Some("\u{2122}"),
        "larr" => Some("\u{2190}"),
        "uarr" => Some("\u{2191}"),
        "rarr" => Some("\u{2192}"),
        "darr" => Some("\u{2193}"),
        "harr" => Some("\u{2194}"),
        "check" => Some("\u{2713}"),
        "cross" => Some("\u{2717}"),
        "ensp" => Some("\u{2002}"),
        "emsp" => Some("\u{2003}"),
        "thinsp" => Some("\u{2009}"),
        "zwnj" => Some("\u{200C}"),
        "zwj" => Some("\u{200D}"),
        "lrm" => Some("\u{200E}"),
        "rlm" => Some("\u{200F}"),
        "ccedil" => Some("\u{00E7}"),
        "Ccedil" => Some("\u{00C7}"),
        "ouml" => Some("\u{00F6}"),
        "Ouml" => Some("\u{00D6}"),
        "uuml" => Some("\u{00FC}"),
        "Uuml" => Some("\u{00DC}"),
        _ => None,
    }
}
