//! Compact CSS Syntax Level 3 tokenizer and error-recovering stylesheet parser.
//!
//! Supports qualified style rules, declarations (including `--custom-properties` and
//! `!important`), and at-rules (`@media`, `@supports`, `@layer`, `@font-face`).

/// A single CSS lexical token.
#[derive(Debug, Clone, PartialEq)]
pub enum CssToken {
    Ident(String),
    Function(String),
    AtKeyword(String),
    Hash(String),
    String(String),
    Number(f32),
    Percentage(f32),
    Dimension(f32, String),
    Delim(char),
    Colon,
    Semicolon,
    Comma,
    LBracket,
    RBracket,
    LParen,
    RParen,
    LBrace,
    RBrace,
    Whitespace,
}

/// A parsed CSS property declaration (`name: value [!important]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    pub name: String,
    pub value: String,
    pub important: bool,
}

/// A qualified style rule (`selectors { declarations }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleRule {
    pub selector_text: String,
    pub declarations: Vec<Declaration>,
}

/// A parsed `@font-face` descriptor block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFaceRule {
    pub descriptors: Vec<Declaration>,
}

/// Top-level or nested stylesheet rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rule {
    Style(StyleRule),
    Media {
        condition: String,
        rules: Vec<Rule>,
    },
    Supports {
        condition: String,
        rules: Vec<Rule>,
    },
    LayerBlock {
        name: Option<String>,
        rules: Vec<Rule>,
    },
    LayerOrder(Vec<String>),
    FontFace(FontFaceRule),
}

/// Parsed CSS stylesheet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stylesheet {
    pub rules: Vec<Rule>,
}

/// Tokenizes CSS source text per CSS Syntax Level 3 (stripping `/* ... */` comments).
#[must_use]
pub fn tokenize(input: &str) -> Vec<CssToken> {
    let chars: Vec<char> = input.chars().collect();
    let mut pos = 0_usize;
    let mut tokens = Vec::new();

    while pos < chars.len() {
        let ch = chars[pos];

        // Comments: `/* ... */`
        if ch == '/' && chars.get(pos + 1) == Some(&'*') {
            pos += 2;
            while pos + 1 < chars.len() && !(chars[pos] == '*' && chars[pos + 1] == '/') {
                pos += 1;
            }
            pos = (pos + 2).min(chars.len());
            continue;
        }

        if ch.is_ascii_whitespace() {
            while pos < chars.len() && chars[pos].is_ascii_whitespace() {
                pos += 1;
            }
            tokens.push(CssToken::Whitespace);
            continue;
        }

        match ch {
            ':' => {
                pos += 1;
                tokens.push(CssToken::Colon);
            }
            ';' => {
                pos += 1;
                tokens.push(CssToken::Semicolon);
            }
            ',' => {
                pos += 1;
                tokens.push(CssToken::Comma);
            }
            '[' => {
                pos += 1;
                tokens.push(CssToken::LBracket);
            }
            ']' => {
                pos += 1;
                tokens.push(CssToken::RBracket);
            }
            '(' => {
                pos += 1;
                tokens.push(CssToken::LParen);
            }
            ')' => {
                pos += 1;
                tokens.push(CssToken::RParen);
            }
            '{' => {
                pos += 1;
                tokens.push(CssToken::LBrace);
            }
            '}' => {
                pos += 1;
                tokens.push(CssToken::RBrace);
            }
            '"' | '\'' => {
                let s = consume_string(&chars, &mut pos, ch);
                tokens.push(CssToken::String(s));
            }
            '#' => {
                pos += 1;
                if pos < chars.len() && is_ident_char(chars[pos]) {
                    let name = consume_ident(&chars, &mut pos);
                    tokens.push(CssToken::Hash(name));
                } else {
                    tokens.push(CssToken::Delim('#'));
                }
            }
            '@' => {
                if chars.get(pos + 1).is_some_and(|&c| is_ident_start(c)) {
                    pos += 1;
                    let kw = consume_ident(&chars, &mut pos);
                    tokens.push(CssToken::AtKeyword(kw.to_ascii_lowercase()));
                } else {
                    pos += 1;
                    tokens.push(CssToken::Delim('@'));
                }
            }
            _ if starts_number(&chars, pos) => {
                let val = consume_number(&chars, &mut pos);
                if chars.get(pos) == Some(&'%') {
                    pos += 1;
                    tokens.push(CssToken::Percentage(val));
                } else if pos < chars.len() && is_ident_start(chars[pos]) {
                    let unit = consume_ident(&chars, &mut pos).to_ascii_lowercase();
                    tokens.push(CssToken::Dimension(val, unit));
                } else {
                    tokens.push(CssToken::Number(val));
                }
            }
            _ if starts_ident(&chars, pos) => {
                let name = consume_ident(&chars, &mut pos);
                if chars.get(pos) == Some(&'(') {
                    pos += 1;
                    tokens.push(CssToken::Function(name));
                } else {
                    tokens.push(CssToken::Ident(name));
                }
            }
            _ => {
                pos += 1;
                tokens.push(CssToken::Delim(ch));
            }
        }
    }

    tokens
}

/// Parses a CSS stylesheet string with error recovery on invalid rules/declarations.
#[must_use]
pub fn parse_stylesheet(css: &str) -> Stylesheet {
    let stripped = strip_comments(css);
    let mut parser = SheetParser {
        bytes: stripped.as_bytes(),
        src: &stripped,
        pos: 0,
    };
    Stylesheet {
        rules: parser.parse_rule_list(false),
    }
}

/// Parses a semicolon-separated declaration list (used for inline `style="..."` or rule bodies).
#[must_use]
pub fn parse_declaration_list(input: &str) -> Vec<Declaration> {
    let stripped = strip_comments(input);
    let mut decls = Vec::new();
    for raw in split_top_level(&stripped, ';') {
        if let Some(decl) = parse_single_declaration(raw) {
            decls.push(decl);
        }
    }
    decls
}

fn parse_single_declaration(raw: &str) -> Option<Declaration> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let colon = trimmed.find(':')?;
    let raw_name = trimmed[..colon].trim();
    if raw_name.is_empty() || raw_name.contains(char::is_whitespace) {
        return None;
    }
    let name = if raw_name.starts_with("--") {
        // Custom property names are case-sensitive per CSS Custom Properties spec.
        raw_name.to_owned()
    } else {
        raw_name.to_ascii_lowercase()
    };

    let mut value = trimmed[colon + 1..].trim();
    let mut important = false;
    if let Some(bang_idx) = value.rfind('!') {
        let after_bang = value[bang_idx + 1..].trim();
        if after_bang.eq_ignore_ascii_case("important") {
            important = true;
            value = value[..bang_idx].trim();
        }
    }
    if value.is_empty() && !name.starts_with("--") {
        return None;
    }

    Some(Declaration {
        name,
        value: value.to_owned(),
        important,
    })
}

struct SheetParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl SheetParser<'_> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn parse_rule_list(&mut self, stop_at_rbrace: bool) -> Vec<Rule> {
        let mut rules = Vec::new();
        loop {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                break;
            }
            match self.bytes[self.pos] {
                b'}' if stop_at_rbrace => {
                    self.pos += 1;
                    break;
                }
                b'}' | b';' => {
                    // Stray delimiter: skip cleanly for error recovery.
                    self.pos += 1;
                }
                b'@' => {
                    if let Some(rule) = self.parse_at_rule() {
                        rules.push(rule);
                    }
                }
                _ => {
                    if let Some(rule) = self.parse_style_rule() {
                        rules.push(rule);
                    }
                }
            }
        }
        rules
    }

    fn parse_at_rule(&mut self) -> Option<Rule> {
        self.pos += 1; // skip '@'
        let name_start = self.pos;
        while self.pos < self.bytes.len()
            && (self.bytes[self.pos].is_ascii_alphanumeric() || self.bytes[self.pos] == b'-')
        {
            self.pos += 1;
        }
        let kw = self.src[name_start..self.pos].to_ascii_lowercase();
        let prelude_start = self.pos;

        // Read prelude until top-level '{' or ';'
        let mut paren_depth = 0_u32;
        let mut quote: Option<u8> = None;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if let Some(q) = quote {
                if b == b'\\' && self.pos + 1 < self.bytes.len() {
                    self.pos += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                self.pos += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b'{' | b';' if paren_depth == 0 => break,
                _ => {}
            }
            self.pos += 1;
        }

        let prelude = self.src[prelude_start..self.pos].trim().to_owned();
        if self.pos >= self.bytes.len() {
            return None;
        }

        let terminator = self.bytes[self.pos];
        self.pos += 1;

        if terminator == b';' {
            if kw == "layer" {
                let names: Vec<String> = prelude
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                if !names.is_empty() {
                    return Some(Rule::LayerOrder(names));
                }
            }
            return None;
        }

        // Block at-rule (`{ ... }`)
        match kw.as_str() {
            "media" => {
                let nested = self.parse_rule_list(true);
                Some(Rule::Media {
                    condition: prelude,
                    rules: nested,
                })
            }
            "supports" => {
                let nested = self.parse_rule_list(true);
                Some(Rule::Supports {
                    condition: prelude,
                    rules: nested,
                })
            }
            "layer" => {
                let nested = self.parse_rule_list(true);
                let name = if prelude.is_empty() {
                    None
                } else {
                    Some(prelude)
                };
                Some(Rule::LayerBlock {
                    name,
                    rules: nested,
                })
            }
            "font-face" => {
                let block = self.consume_balanced_block();
                Some(Rule::FontFace(FontFaceRule {
                    descriptors: parse_declaration_list(&block),
                }))
            }
            _ => {
                // Unknown block at-rule: consume balanced block and recover cleanly.
                let _ = self.consume_balanced_block();
                None
            }
        }
    }

    fn parse_style_rule(&mut self) -> Option<Rule> {
        let sel_start = self.pos;
        let mut bracket_depth = 0_u32;
        let mut paren_depth = 0_u32;
        let mut quote: Option<u8> = None;

        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if let Some(q) = quote {
                if b == b'\\' && self.pos + 1 < self.bytes.len() {
                    self.pos += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                self.pos += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'[' => bracket_depth += 1,
                b']' => bracket_depth = bracket_depth.saturating_sub(1),
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b'{' if bracket_depth == 0 && paren_depth == 0 => break,
                b';' if bracket_depth == 0 && paren_depth == 0 => {
                    // Stray semicolon in selector prelude: discard broken statement and recover.
                    self.pos += 1;
                    return None;
                }
                b'}' if bracket_depth == 0 && paren_depth == 0 => {
                    // Malformed selector terminated by closing brace: recover cleanly.
                    return None;
                }
                _ => {}
            }
            self.pos += 1;
        }

        let selector_text = self.src[sel_start..self.pos].trim().to_owned();
        if self.pos >= self.bytes.len() || self.bytes[self.pos] != b'{' {
            return None;
        }
        self.pos += 1; // skip '{'
        let body = self.consume_balanced_block();
        if selector_text.is_empty() {
            return None;
        }
        Some(Rule::Style(StyleRule {
            selector_text,
            declarations: parse_declaration_list(&body),
        }))
    }

    fn consume_balanced_block(&mut self) -> String {
        let start = self.pos;
        let mut depth = 1_u32;
        let mut quote: Option<u8> = None;

        while self.pos < self.bytes.len() && depth > 0 {
            let b = self.bytes[self.pos];
            if let Some(q) = quote {
                if b == b'\\' && self.pos + 1 < self.bytes.len() {
                    self.pos += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                self.pos += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            self.pos += 1;
        }

        let end = if depth == 0 {
            self.pos.saturating_sub(1)
        } else {
            self.pos
        };
        self.src[start..end].to_owned()
    }
}

fn strip_comments(input: &str) -> String {
    if !input.contains("/*") {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0_usize;
    let mut quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            out.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                out.push(bytes[i + 1] as char);
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(' ');
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(crate) fn split_top_level(input: &str, delim: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0_usize;
    let mut paren = 0_u32;
    let mut bracket = 0_u32;
    let mut quote: Option<char> = None;
    let mut escaped = false;

    for (idx, ch) in input.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(q) = quote {
            if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '[' => bracket += 1,
            ']' => bracket = bracket.saturating_sub(1),
            c if c == delim && paren == 0 && bracket == 0 => {
                parts.push(&input[start..idx]);
                start = idx + ch.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&input[start..]);
    parts
}

fn consume_string(chars: &[char], pos: &mut usize, quote: char) -> String {
    *pos += 1;
    let mut out = String::new();
    while *pos < chars.len() {
        let ch = chars[*pos];
        *pos += 1;
        if ch == quote {
            break;
        }
        if ch == '\\' && *pos < chars.len() {
            out.push(chars[*pos]);
            *pos += 1;
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_ident_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_' || ch == '-' || !ch.is_ascii()
}

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || !ch.is_ascii()
}

fn starts_ident(chars: &[char], pos: usize) -> bool {
    let Some(&c0) = chars.get(pos) else {
        return false;
    };
    if c0 == '-' {
        return chars.get(pos + 1).is_some_and(|&c1| {
            c1 == '-' || c1.is_ascii_alphabetic() || c1 == '_' || !c1.is_ascii()
        });
    }
    is_ident_start(c0)
}

fn consume_ident(chars: &[char], pos: &mut usize) -> String {
    let mut out = String::new();
    while *pos < chars.len() && is_ident_char(chars[*pos]) {
        out.push(chars[*pos]);
        *pos += 1;
    }
    out
}

fn starts_number(chars: &[char], pos: usize) -> bool {
    let Some(&c0) = chars.get(pos) else {
        return false;
    };
    if c0.is_ascii_digit() {
        return true;
    }
    if c0 == '.' {
        return chars.get(pos + 1).is_some_and(char::is_ascii_digit);
    }
    if c0 == '+' || c0 == '-' {
        return match chars.get(pos + 1) {
            Some(c1) if c1.is_ascii_digit() => true,
            Some('.') => chars.get(pos + 2).is_some_and(char::is_ascii_digit),
            _ => false,
        };
    }
    false
}

fn consume_number(chars: &[char], pos: &mut usize) -> f32 {
    let start = *pos;
    if matches!(chars.get(*pos), Some('+' | '-')) {
        *pos += 1;
    }
    while *pos < chars.len() && chars[*pos].is_ascii_digit() {
        *pos += 1;
    }
    if chars.get(*pos) == Some(&'.') && chars.get(*pos + 1).is_some_and(char::is_ascii_digit) {
        *pos += 1;
        while *pos < chars.len() && chars[*pos].is_ascii_digit() {
            *pos += 1;
        }
    }
    let text: String = chars[start..*pos].iter().collect();
    text.parse::<f32>().unwrap_or(0.0)
}
