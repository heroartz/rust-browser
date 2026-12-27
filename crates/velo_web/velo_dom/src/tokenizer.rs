//! WHATWG HTML5 §13.2.5 Tokenizer.
//!
//! Supports `Data`, `Rcdata`, `Rawtext`, `ScriptData` (including escaped & double-escaped
//! script states), `Plaintext`, comments (including abrupt-closing & bogus comments),
//! DOCTYPE with PUBLIC/SYSTEM identifiers, foreign CDATA sections, and entity decoding.

use crate::entities::decode_entities;

/// Active tokenizer state controlled cooperatively by the Tree Builder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenizerState {
    Data,
    Rcdata,
    Rawtext,
    ScriptData,
    Plaintext,
}

/// Token emitted by the HTML5 tokenizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    Doctype {
        name: Option<String>,
        public_id: Option<String>,
        system_id: Option<String>,
        force_quirks: bool,
    },
    StartTag {
        name: String,
        attributes: Vec<(String, String)>,
        self_closing: bool,
    },
    EndTag {
        name: String,
    },
    Comment(String),
    Text(String),
    Eof,
}

/// Streaming pull-based WHATWG HTML5 tokenizer.
pub struct Tokenizer {
    chars: Vec<char>,
    pos: usize,
    state: TokenizerState,
    last_start_tag: String,
    allow_cdata: bool,
}

impl Tokenizer {
    /// Creates a new tokenizer with WHATWG §13.2.3.5 newline normalization (`\r\n` / `\r` -> `\n`).
    #[must_use]
    pub fn new(input: &str) -> Self {
        let mut chars = Vec::with_capacity(input.len());
        let mut iter = input.chars().peekable();
        while let Some(ch) = iter.next() {
            if ch == '\r' {
                if iter.peek() == Some(&'\n') {
                    let _ = iter.next();
                }
                chars.push('\n');
            } else {
                chars.push(ch);
            }
        }
        Self {
            chars,
            pos: 0,
            state: TokenizerState::Data,
            last_start_tag: String::new(),
            allow_cdata: false,
        }
    }

    pub fn set_state(&mut self, state: TokenizerState) {
        self.state = state;
    }

    pub fn set_last_start_tag(&mut self, name: &str) {
        self.last_start_tag.clear();
        self.last_start_tag.push_str(name);
    }

    pub fn set_allow_cdata(&mut self, allow: bool) {
        self.allow_cdata = allow;
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.chars.get(self.pos).copied()?;
        self.pos += 1;
        Some(ch)
    }

    fn starts_with_ignore_ascii_case(&self, pat: &str) -> bool {
        for (idx, expected) in (self.pos..).zip(pat.chars()) {
            let Some(&actual) = self.chars.get(idx) else {
                return false;
            };
            if !actual.eq_ignore_ascii_case(&expected) {
                return false;
            }
        }
        true
    }

    fn starts_with_exact(&self, pat: &str) -> bool {
        for (idx, expected) in (self.pos..).zip(pat.chars()) {
            let Some(&actual) = self.chars.get(idx) else {
                return false;
            };
            if actual != expected {
                return false;
            }
        }
        true
    }

    /// Produces the next HTML5 `Token`.
    pub fn next_token(&mut self) -> Token {
        if self.pos >= self.chars.len() {
            return Token::Eof;
        }
        match self.state {
            TokenizerState::Data => self.next_in_data(),
            TokenizerState::Rcdata => self.next_in_raw_or_rcdata(true),
            TokenizerState::Rawtext => self.next_in_raw_or_rcdata(false),
            TokenizerState::ScriptData => self.next_in_script_data(),
            TokenizerState::Plaintext => self.next_in_plaintext(),
        }
    }

    fn next_in_data(&mut self) -> Token {
        if self.peek() == Some('<') {
            return self.read_tag_open();
        }
        let mut raw = String::new();
        while let Some(ch) = self.peek() {
            if ch == '<' {
                break;
            }
            self.pos += 1;
            raw.push(ch);
        }
        Token::Text(decode_entities(&raw, false))
    }

    fn next_in_plaintext(&mut self) -> Token {
        let mut out = String::new();
        while let Some(ch) = self.bump() {
            out.push(if ch == '\0' { '\u{FFFD}' } else { ch });
        }
        Token::Text(out)
    }

    fn is_appropriate_end_tag_at(&self, pos: usize) -> bool {
        if self.last_start_tag.is_empty() {
            return false;
        }
        if self.chars.get(pos) != Some(&'<') || self.chars.get(pos + 1) != Some(&'/') {
            return false;
        }
        let mut idx = pos + 2;
        for expected in self.last_start_tag.chars() {
            let Some(&actual) = self.chars.get(idx) else {
                return false;
            };
            if !actual.eq_ignore_ascii_case(&expected) {
                return false;
            }
            idx += 1;
        }
        matches!(
            self.chars.get(idx).copied(),
            Some('\t' | '\n' | '\x0C' | ' ' | '/' | '>') | None
        )
    }

    fn next_in_raw_or_rcdata(&mut self, decode: bool) -> Token {
        if self.is_appropriate_end_tag_at(self.pos) {
            self.pos += 2; // consume "</"
            self.state = TokenizerState::Data;
            return self.read_end_tag_after_slash();
        }
        let mut raw = String::new();
        while let Some(ch) = self.peek() {
            if ch == '<' && self.is_appropriate_end_tag_at(self.pos) {
                break;
            }
            self.pos += 1;
            raw.push(if ch == '\0' { '\u{FFFD}' } else { ch });
        }
        if decode {
            Token::Text(decode_entities(&raw, false))
        } else {
            Token::Text(raw)
        }
    }

    /// WHATWG §13.2.5.4 + §13.2.5.17..31 Script data state with escaped & double-escaped modes.
    fn next_in_script_data(&mut self) -> Token {
        if self.is_appropriate_end_tag_at(self.pos) {
            self.pos += 2;
            self.state = TokenizerState::Data;
            return self.read_end_tag_after_slash();
        }

        let mut raw = String::new();
        let mut escaped = false;
        let mut double_escaped = false;

        while let Some(ch) = self.peek() {
            if !double_escaped && ch == '<' && self.is_appropriate_end_tag_at(self.pos) {
                break;
            }

            if !escaped && self.starts_with_exact("<!--") {
                escaped = true;
                for _ in 0..4 {
                    if let Some(c) = self.bump() {
                        raw.push(c);
                    }
                }
                continue;
            }

            if escaped && self.starts_with_exact("-->") {
                escaped = false;
                double_escaped = false;
                for _ in 0..3 {
                    if let Some(c) = self.bump() {
                        raw.push(c);
                    }
                }
                continue;
            }

            if escaped && !double_escaped && self.matches_script_boundary("<script") {
                double_escaped = true;
                for _ in 0..7 {
                    if let Some(c) = self.bump() {
                        raw.push(c);
                    }
                }
                continue;
            }

            if double_escaped && self.matches_script_boundary("</script") {
                double_escaped = false;
                for _ in 0..8 {
                    if let Some(c) = self.bump() {
                        raw.push(c);
                    }
                }
                continue;
            }

            self.pos += 1;
            raw.push(if ch == '\0' { '\u{FFFD}' } else { ch });
        }

        Token::Text(raw)
    }

    fn matches_script_boundary(&self, prefix: &str) -> bool {
        if !self.starts_with_ignore_ascii_case(prefix) {
            return false;
        }
        let after = self.chars.get(self.pos + prefix.len()).copied();
        matches!(after, Some('\t' | '\n' | '\x0C' | ' ' | '/' | '>') | None)
    }

    fn read_tag_open(&mut self) -> Token {
        self.pos += 1; // consume '<'
        match self.peek() {
            Some('!') => {
                self.pos += 1;
                self.read_markup_declaration()
            }
            Some('/') => {
                self.pos += 1;
                self.read_end_tag_open()
            }
            Some('?') => self.read_bogus_comment(),
            Some(ch) if ch.is_ascii_alphabetic() => self.read_start_tag(),
            _ => Token::Text("<".to_owned()),
        }
    }

    fn read_end_tag_open(&mut self) -> Token {
        match self.peek() {
            Some(ch) if ch.is_ascii_alphabetic() => self.read_end_tag_after_slash(),
            Some('>') => {
                self.pos += 1;
                self.next_token()
            }
            None => Token::Text("</".to_owned()),
            Some(_) => self.read_bogus_comment(),
        }
    }

    fn read_end_tag_after_slash(&mut self) -> Token {
        let mut name = String::new();
        while let Some(ch) = self.peek() {
            if is_ascii_whitespace(ch) || ch == '/' || ch == '>' {
                break;
            }
            self.pos += 1;
            if ch == '\0' {
                name.push('\u{FFFD}');
            } else {
                name.push(ch.to_ascii_lowercase());
            }
        }
        // Consume any trailing attributes/garbage until '>'
        let _ = self.read_attributes_until_gt();
        Token::EndTag { name }
    }

    fn read_start_tag(&mut self) -> Token {
        let mut name = String::new();
        while let Some(ch) = self.peek() {
            if is_ascii_whitespace(ch) || ch == '/' || ch == '>' {
                break;
            }
            self.pos += 1;
            if ch == '\0' {
                name.push('\u{FFFD}');
            } else {
                name.push(ch.to_ascii_lowercase());
            }
        }
        let (attributes, self_closing) = self.read_attributes_until_gt();
        self.last_start_tag.clear();
        self.last_start_tag.push_str(&name);
        Token::StartTag {
            name,
            attributes,
            self_closing,
        }
    }

    fn read_attributes_until_gt(&mut self) -> (Vec<(String, String)>, bool) {
        let mut attrs: Vec<(String, String)> = Vec::new();
        let mut self_closing = false;

        loop {
            self.skip_whitespace();
            match self.peek() {
                None => break,
                Some('>') => {
                    self.pos += 1;
                    break;
                }
                Some('/') => {
                    self.pos += 1;
                    if self.peek() == Some('>') {
                        self.pos += 1;
                        self_closing = true;
                        break;
                    }
                }
                Some(_) => {
                    let mut attr_name = String::new();
                    while let Some(ch) = self.peek() {
                        if is_ascii_whitespace(ch) || ch == '=' || ch == '/' || ch == '>' {
                            break;
                        }
                        self.pos += 1;
                        if ch == '\0' {
                            attr_name.push('\u{FFFD}');
                        } else {
                            attr_name.push(ch.to_ascii_lowercase());
                        }
                    }

                    self.skip_whitespace();
                    let attr_val = if self.peek() == Some('=') {
                        self.pos += 1;
                        self.skip_whitespace();
                        self.read_attribute_value()
                    } else {
                        String::new()
                    };

                    if !attr_name.is_empty() && !attrs.iter().any(|(k, _)| k == &attr_name) {
                        attrs.push((attr_name, attr_val));
                    }
                }
            }
        }

        (attrs, self_closing)
    }

    fn read_attribute_value(&mut self) -> String {
        match self.peek() {
            Some('"') => {
                self.pos += 1;
                let mut raw = String::new();
                while let Some(ch) = self.bump() {
                    if ch == '"' {
                        break;
                    }
                    raw.push(if ch == '\0' { '\u{FFFD}' } else { ch });
                }
                decode_entities(&raw, true)
            }
            Some('\'') => {
                self.pos += 1;
                let mut raw = String::new();
                while let Some(ch) = self.bump() {
                    if ch == '\'' {
                        break;
                    }
                    raw.push(if ch == '\0' { '\u{FFFD}' } else { ch });
                }
                decode_entities(&raw, true)
            }
            Some('>') | None => String::new(),
            Some(_) => {
                let mut raw = String::new();
                while let Some(ch) = self.peek() {
                    if is_ascii_whitespace(ch) || ch == '>' {
                        break;
                    }
                    self.pos += 1;
                    raw.push(if ch == '\0' { '\u{FFFD}' } else { ch });
                }
                decode_entities(&raw, true)
            }
        }
    }

    fn read_markup_declaration(&mut self) -> Token {
        if self.starts_with_exact("--") {
            self.pos += 2;
            return self.read_comment();
        }
        if self.starts_with_ignore_ascii_case("DOCTYPE") {
            self.pos += 7;
            return self.read_doctype();
        }
        if self.allow_cdata && self.starts_with_exact("[CDATA[") {
            self.pos += 7;
            return self.read_cdata_section();
        }
        self.read_bogus_comment()
    }

    fn read_comment(&mut self) -> Token {
        // Abrupt-closing empty comments: `<!-->` and `<!--->`
        if self.peek() == Some('>') {
            self.pos += 1;
            return Token::Comment(String::new());
        }
        if self.peek() == Some('-') && self.peek_at(1) == Some('>') {
            self.pos += 2;
            return Token::Comment(String::new());
        }

        let mut data = String::new();
        while let Some(ch) = self.peek() {
            if self.starts_with_exact("-->") {
                self.pos += 3;
                break;
            }
            if self.starts_with_exact("--!>") {
                self.pos += 4;
                break;
            }
            self.pos += 1;
            data.push(if ch == '\0' { '\u{FFFD}' } else { ch });
        }
        Token::Comment(data)
    }

    fn read_bogus_comment(&mut self) -> Token {
        let mut data = String::new();
        while let Some(ch) = self.bump() {
            if ch == '>' {
                break;
            }
            data.push(if ch == '\0' { '\u{FFFD}' } else { ch });
        }
        Token::Comment(data)
    }

    fn read_cdata_section(&mut self) -> Token {
        let mut data = String::new();
        while let Some(ch) = self.peek() {
            if self.starts_with_exact("]]>") {
                self.pos += 3;
                break;
            }
            self.pos += 1;
            data.push(ch);
        }
        Token::Text(data)
    }

    fn read_doctype(&mut self) -> Token {
        let mut force_quirks = false;
        self.skip_whitespace();
        if self.peek().is_none() {
            return Token::Doctype {
                name: None,
                public_id: None,
                system_id: None,
                force_quirks: true,
            };
        }
        if self.peek() == Some('>') {
            self.pos += 1;
            return Token::Doctype {
                name: None,
                public_id: None,
                system_id: None,
                force_quirks: true,
            };
        }

        let mut name = String::new();
        while let Some(ch) = self.peek() {
            if is_ascii_whitespace(ch) || ch == '>' {
                break;
            }
            self.pos += 1;
            name.push(if ch == '\0' {
                '\u{FFFD}'
            } else {
                ch.to_ascii_lowercase()
            });
        }

        self.skip_whitespace();
        let mut public_id = None;
        let mut system_id = None;

        if self.starts_with_ignore_ascii_case("PUBLIC") {
            self.pos += 6;
            self.skip_whitespace();
            if let Some(pid) = self.read_quoted_doctype_string() {
                public_id = Some(pid);
                self.skip_whitespace();
                if let Some(sid) = self.read_quoted_doctype_string() {
                    system_id = Some(sid);
                }
            } else {
                force_quirks = true;
            }
        } else if self.starts_with_ignore_ascii_case("SYSTEM") {
            self.pos += 6;
            self.skip_whitespace();
            if let Some(sid) = self.read_quoted_doctype_string() {
                system_id = Some(sid);
            } else {
                force_quirks = true;
            }
        }

        // Consume until '>'
        while let Some(ch) = self.bump() {
            if ch == '>' {
                break;
            }
        }

        Token::Doctype {
            name: Some(name),
            public_id,
            system_id,
            force_quirks,
        }
    }

    fn read_quoted_doctype_string(&mut self) -> Option<String> {
        let quote = match self.peek() {
            Some(q @ ('"' | '\'')) => {
                self.pos += 1;
                q
            }
            _ => return None,
        };
        let mut out = String::new();
        while let Some(ch) = self.bump() {
            if ch == quote || ch == '>' {
                if ch == '>' {
                    self.pos -= 1;
                }
                break;
            }
            out.push(if ch == '\0' { '\u{FFFD}' } else { ch });
        }
        Some(out)
    }

    fn skip_whitespace(&mut self) {
        while let Some(ch) = self.peek() {
            if is_ascii_whitespace(ch) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }
}

#[must_use]
fn is_ascii_whitespace(ch: char) -> bool {
    matches!(ch, '\t' | '\n' | '\x0C' | '\r' | ' ')
}
