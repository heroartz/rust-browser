//! Compact ECMAScript lexer using `unicode-ident` for identifier classification.

use thiserror::Error;
use unicode_ident::{is_xid_continue, is_xid_start};

#[derive(Debug, Error)]
pub enum LexError {
    #[error("unterminated string literal at offset {0}")]
    UnterminatedString(usize),
    #[error("unterminated regex literal at offset {0}")]
    UnterminatedRegex(usize),
    #[error("unterminated template literal at offset {0}")]
    UnterminatedTemplate(usize),
    #[error("unexpected character `{ch}` at offset {pos}")]
    UnexpectedChar { ch: char, pos: usize },
    #[error("invalid number literal `{0}`")]
    InvalidNumber(String),
}

/// Lexical token kinds emitted by `tokenize`.
#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    // Literals
    Num(f64),
    Str(String),
    Regex(String, String),
    TemplateNoSub(String),
    TemplateHead(String),
    TemplateMid(String),
    TemplateTail(String),
    Ident(String),

    // Keywords
    KwVar,
    KwLet,
    KwConst,
    KwFunction,
    KwReturn,
    KwIf,
    KwElse,
    KwWhile,
    KwFor,
    KwOf,
    KwIn,
    KwBreak,
    KwContinue,
    KwTrue,
    KwFalse,
    KwNull,
    KwUndefined,
    KwThis,
    KwNew,
    KwClass,
    KwExtends,
    KwSuper,
    KwStatic,
    KwTry,
    KwCatch,
    KwFinally,
    KwThrow,
    KwTypeof,
    KwDelete,
    KwVoid,
    KwInstanceof,
    KwAsync,
    KwAwait,
    KwImport,
    KwExport,
    KwFrom,
    KwAs,
    KwDefault,

    // Punctuation & Operators
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semi,
    Comma,
    Dot,
    DotDotDot,
    Colon,
    Question,
    QuestionDot,
    QuestionQuestion,
    Arrow,
    Plus,
    Minus,
    Star,
    StarStar,
    Slash,
    Percent,
    PlusPlus,
    MinusMinus,
    Bang,
    Tilde,
    Amp,
    Pipe,
    Caret,
    AmpAmp,
    PipePipe,
    Shl,
    Shr,
    Ushr,
    Eq,
    EqEq,
    EqEqEq,
    BangEq,
    BangEqEq,
    Lt,
    Le,
    Gt,
    Ge,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,

    Eof,
}

#[derive(Debug, Clone)]
pub struct Token {
    pub kind: Tok,
    pub pos: usize,
    pub line_before: bool,
}

/// Tokenizes JavaScript source into a stream ending with `Tok::Eof`.
pub fn tokenize(src: &str) -> Result<Vec<Token>, LexError> {
    let chars: Vec<char> = src.chars().collect();
    let mut pos = 0_usize;
    let mut tokens: Vec<Token> = Vec::new();
    let mut brace_template_stack: Vec<u32> = Vec::new();
    let mut can_regex = true;

    while pos < chars.len() {
        let mut saw_newline = false;
        // Skip whitespace and comments
        loop {
            while pos < chars.len() && chars[pos].is_whitespace() {
                if matches!(chars[pos], '\n' | '\r') {
                    saw_newline = true;
                }
                pos += 1;
            }
            if pos + 1 < chars.len() && chars[pos] == '/' && chars[pos + 1] == '/' {
                pos += 2;
                while pos < chars.len() && !matches!(chars[pos], '\n' | '\r') {
                    pos += 1;
                }
                continue;
            }
            if pos + 1 < chars.len() && chars[pos] == '/' && chars[pos + 1] == '*' {
                pos += 2;
                while pos + 1 < chars.len() && !(chars[pos] == '*' && chars[pos + 1] == '/') {
                    if matches!(chars[pos], '\n' | '\r') {
                        saw_newline = true;
                    }
                    pos += 1;
                }
                pos = (pos + 2).min(chars.len());
                continue;
            }
            break;
        }
        if pos >= chars.len() {
            break;
        }

        let start = pos;
        let ch = chars[pos];

        // Template continuation after closing `}` of `${expr}`
        if ch == '}' && brace_template_stack.last() == Some(&0) {
            let _ = brace_template_stack.pop();
            pos += 1;
            let (text, has_expr) = read_template_chunk(&chars, &mut pos, start)?;
            if has_expr {
                brace_template_stack.push(0);
                tokens.push(Token {
                    kind: Tok::TemplateMid(text),
                    pos: start,
                    line_before: saw_newline,
                });
                can_regex = true;
            } else {
                tokens.push(Token {
                    kind: Tok::TemplateTail(text),
                    pos: start,
                    line_before: saw_newline,
                });
                can_regex = false;
            }
            continue;
        }

        if ch == '`' {
            pos += 1;
            let (text, has_expr) = read_template_chunk(&chars, &mut pos, start)?;
            if has_expr {
                brace_template_stack.push(0);
                tokens.push(Token {
                    kind: Tok::TemplateHead(text),
                    pos: start,
                    line_before: saw_newline,
                });
                can_regex = true;
            } else {
                tokens.push(Token {
                    kind: Tok::TemplateNoSub(text),
                    pos: start,
                    line_before: saw_newline,
                });
                can_regex = false;
            }
            continue;
        }

        if ch == '\'' || ch == '"' {
            let s = read_string(&chars, &mut pos, ch, start)?;
            tokens.push(Token {
                kind: Tok::Str(s),
                pos: start,
                line_before: saw_newline,
            });
            can_regex = false;
            continue;
        }

        if ch == '/' && can_regex {
            let (pat, flags) = read_regex(&chars, &mut pos, start)?;
            tokens.push(Token {
                kind: Tok::Regex(pat, flags),
                pos: start,
                line_before: saw_newline,
            });
            can_regex = false;
            continue;
        }

        if ch.is_ascii_digit()
            || (ch == '.' && chars.get(pos + 1).is_some_and(char::is_ascii_digit))
        {
            let num = read_number(&chars, &mut pos)?;
            tokens.push(Token {
                kind: Tok::Num(num),
                pos: start,
                line_before: saw_newline,
            });
            can_regex = false;
            continue;
        }

        if is_js_ident_start(ch) {
            let word = read_ident(&chars, &mut pos);
            let kind = keyword_or_ident(word);
            can_regex = matches!(
                kind,
                Tok::KwReturn
                    | Tok::KwThrow
                    | Tok::KwTypeof
                    | Tok::KwDelete
                    | Tok::KwVoid
                    | Tok::KwIn
                    | Tok::KwOf
                    | Tok::KwInstanceof
                    | Tok::KwNew
                    | Tok::KwElse
                    | Tok::KwAwait
                    | Tok::KwDefault
            );
            tokens.push(Token {
                kind,
                pos: start,
                line_before: saw_newline,
            });
            continue;
        }

        let kind = read_punct(&chars, &mut pos)?;
        if kind == Tok::LBrace
            && let Some(depth) = brace_template_stack.last_mut()
        {
            *depth += 1;
        } else if kind == Tok::RBrace
            && let Some(depth) = brace_template_stack.last_mut()
            && *depth > 0
        {
            *depth -= 1;
        }

        can_regex = !matches!(
            kind,
            Tok::RParen | Tok::RBracket | Tok::RBrace | Tok::PlusPlus | Tok::MinusMinus
        );
        tokens.push(Token {
            kind,
            pos: start,
            line_before: saw_newline,
        });
    }

    tokens.push(Token {
        kind: Tok::Eof,
        pos,
        line_before: false,
    });
    Ok(tokens)
}

fn is_js_ident_start(ch: char) -> bool {
    ch == '_' || ch == '$' || ch.is_ascii_alphabetic() || (!ch.is_ascii() && is_xid_start(ch))
}

fn is_js_ident_continue(ch: char) -> bool {
    ch == '_' || ch == '$' || ch.is_ascii_alphanumeric() || (!ch.is_ascii() && is_xid_continue(ch))
}

fn read_ident(chars: &[char], pos: &mut usize) -> String {
    let mut out = String::new();
    while *pos < chars.len() && is_js_ident_continue(chars[*pos]) {
        out.push(chars[*pos]);
        *pos += 1;
    }
    out
}

fn keyword_or_ident(word: String) -> Tok {
    match word.as_str() {
        "var" => Tok::KwVar,
        "let" => Tok::KwLet,
        "const" => Tok::KwConst,
        "function" => Tok::KwFunction,
        "return" => Tok::KwReturn,
        "if" => Tok::KwIf,
        "else" => Tok::KwElse,
        "while" => Tok::KwWhile,
        "for" => Tok::KwFor,
        "of" => Tok::KwOf,
        "in" => Tok::KwIn,
        "break" => Tok::KwBreak,
        "continue" => Tok::KwContinue,
        "true" => Tok::KwTrue,
        "false" => Tok::KwFalse,
        "null" => Tok::KwNull,
        "undefined" => Tok::KwUndefined,
        "this" => Tok::KwThis,
        "new" => Tok::KwNew,
        "class" => Tok::KwClass,
        "extends" => Tok::KwExtends,
        "super" => Tok::KwSuper,
        "static" => Tok::KwStatic,
        "try" => Tok::KwTry,
        "catch" => Tok::KwCatch,
        "finally" => Tok::KwFinally,
        "throw" => Tok::KwThrow,
        "typeof" => Tok::KwTypeof,
        "delete" => Tok::KwDelete,
        "void" => Tok::KwVoid,
        "instanceof" => Tok::KwInstanceof,
        "async" => Tok::KwAsync,
        "await" => Tok::KwAwait,
        "import" => Tok::KwImport,
        "export" => Tok::KwExport,
        "from" => Tok::KwFrom,
        "as" => Tok::KwAs,
        "default" => Tok::KwDefault,
        _ => Tok::Ident(word),
    }
}

fn read_number(chars: &[char], pos: &mut usize) -> Result<f64, LexError> {
    let start = *pos;
    if chars[*pos] == '0'
        && let Some(&prefix) = chars.get(*pos + 1)
    {
        if matches!(prefix, 'x' | 'X') {
            *pos += 2;
            let digits = read_radix_digits(chars, pos, 16);
            return u64::from_str_radix(&digits, 16)
                .map(|v| v as f64)
                .map_err(|_| LexError::InvalidNumber(digits));
        }
        if matches!(prefix, 'b' | 'B') {
            *pos += 2;
            let digits = read_radix_digits(chars, pos, 2);
            return u64::from_str_radix(&digits, 2)
                .map(|v| v as f64)
                .map_err(|_| LexError::InvalidNumber(digits));
        }
        if matches!(prefix, 'o' | 'O') {
            *pos += 2;
            let digits = read_radix_digits(chars, pos, 8);
            return u64::from_str_radix(&digits, 8)
                .map(|v| v as f64)
                .map_err(|_| LexError::InvalidNumber(digits));
        }
    }

    let mut buf = String::new();
    while *pos < chars.len() && (chars[*pos].is_ascii_digit() || chars[*pos] == '_') {
        if chars[*pos] != '_' {
            buf.push(chars[*pos]);
        }
        *pos += 1;
    }
    if chars.get(*pos) == Some(&'.') && chars.get(*pos + 1) != Some(&'.') {
        buf.push('.');
        *pos += 1;
        while *pos < chars.len() && (chars[*pos].is_ascii_digit() || chars[*pos] == '_') {
            if chars[*pos] != '_' {
                buf.push(chars[*pos]);
            }
            *pos += 1;
        }
    }
    if matches!(chars.get(*pos), Some('e' | 'E')) {
        buf.push('e');
        *pos += 1;
        if matches!(chars.get(*pos), Some('+' | '-')) {
            buf.push(chars[*pos]);
            *pos += 1;
        }
        while *pos < chars.len() && (chars[*pos].is_ascii_digit() || chars[*pos] == '_') {
            if chars[*pos] != '_' {
                buf.push(chars[*pos]);
            }
            *pos += 1;
        }
    }
    let _ = start;
    buf.parse::<f64>().map_err(|_| LexError::InvalidNumber(buf))
}

fn read_radix_digits(chars: &[char], pos: &mut usize, radix: u32) -> String {
    let mut out = String::new();
    while *pos < chars.len() {
        let ch = chars[*pos];
        if ch == '_' {
            *pos += 1;
            continue;
        }
        if ch.is_digit(radix) {
            out.push(ch);
            *pos += 1;
        } else {
            break;
        }
    }
    out
}

fn read_string(
    chars: &[char],
    pos: &mut usize,
    quote: char,
    start: usize,
) -> Result<String, LexError> {
    *pos += 1;
    let mut out = String::new();
    while *pos < chars.len() {
        let ch = chars[*pos];
        *pos += 1;
        if ch == quote {
            return Ok(out);
        }
        if ch == '\\' {
            push_escape(chars, pos, &mut out);
        } else {
            out.push(ch);
        }
    }
    Err(LexError::UnterminatedString(start))
}

fn read_template_chunk(
    chars: &[char],
    pos: &mut usize,
    start: usize,
) -> Result<(String, bool), LexError> {
    let mut out = String::new();
    while *pos < chars.len() {
        let ch = chars[*pos];
        if ch == '`' {
            *pos += 1;
            return Ok((out, false));
        }
        if ch == '$' && chars.get(*pos + 1) == Some(&'{') {
            *pos += 2;
            return Ok((out, true));
        }
        *pos += 1;
        if ch == '\\' {
            push_escape(chars, pos, &mut out);
        } else {
            out.push(ch);
        }
    }
    Err(LexError::UnterminatedTemplate(start))
}

fn push_escape(chars: &[char], pos: &mut usize, out: &mut String) {
    let Some(&esc) = chars.get(*pos) else {
        return;
    };
    *pos += 1;
    match esc {
        'n' => out.push('\n'),
        'r' => out.push('\r'),
        't' => out.push('\t'),
        '0' => out.push('\0'),
        '\\' => out.push('\\'),
        '\'' => out.push('\''),
        '"' => out.push('"'),
        '`' => out.push('`'),
        'u' => {
            if chars.get(*pos) == Some(&'{') {
                *pos += 1;
                let mut hex = String::new();
                while *pos < chars.len() && chars[*pos] != '}' {
                    hex.push(chars[*pos]);
                    *pos += 1;
                }
                if chars.get(*pos) == Some(&'}') {
                    *pos += 1;
                }
                if let Ok(cp) = u32::from_str_radix(&hex, 16)
                    && let Some(c) = char::from_u32(cp)
                {
                    out.push(c);
                }
            } else if *pos + 4 <= chars.len() {
                let hex: String = chars[*pos..*pos + 4].iter().collect();
                *pos += 4;
                if let Ok(cp) = u32::from_str_radix(&hex, 16)
                    && let Some(c) = char::from_u32(cp)
                {
                    out.push(c);
                }
            }
        }
        other => out.push(other),
    }
}

fn read_regex(chars: &[char], pos: &mut usize, start: usize) -> Result<(String, String), LexError> {
    *pos += 1; // skip opening '/'
    let mut pat = String::new();
    let mut in_class = false;
    let mut closed = false;

    while *pos < chars.len() {
        let ch = chars[*pos];
        *pos += 1;
        if ch == '\\' && *pos < chars.len() {
            pat.push(ch);
            pat.push(chars[*pos]);
            *pos += 1;
            continue;
        }
        if ch == '[' {
            in_class = true;
            pat.push(ch);
        } else if ch == ']' {
            in_class = false;
            pat.push(ch);
        } else if ch == '/' && !in_class {
            closed = true;
            break;
        } else if matches!(ch, '\n' | '\r') {
            return Err(LexError::UnterminatedRegex(start));
        } else {
            pat.push(ch);
        }
    }
    if !closed {
        return Err(LexError::UnterminatedRegex(start));
    }
    let mut flags = String::new();
    while *pos < chars.len() && chars[*pos].is_ascii_alphabetic() {
        flags.push(chars[*pos]);
        *pos += 1;
    }
    Ok((pat, flags))
}

fn read_punct(chars: &[char], pos: &mut usize) -> Result<Tok, LexError> {
    let c0 = chars[*pos];
    let c1 = chars.get(*pos + 1).copied();
    let c2 = chars.get(*pos + 2).copied();

    let (tok, len) = match (c0, c1, c2) {
        ('.', Some('.'), Some('.')) => (Tok::DotDotDot, 3),
        ('=', Some('='), Some('=')) => (Tok::EqEqEq, 3),
        ('!', Some('='), Some('=')) => (Tok::BangEqEq, 3),
        ('>', Some('>'), Some('>')) => (Tok::Ushr, 3),
        ('?', Some('.'), _) => (Tok::QuestionDot, 2),
        ('?', Some('?'), _) => (Tok::QuestionQuestion, 2),
        ('=', Some('>'), _) => (Tok::Arrow, 2),
        ('=', Some('='), _) => (Tok::EqEq, 2),
        ('!', Some('='), _) => (Tok::BangEq, 2),
        ('<', Some('='), _) => (Tok::Le, 2),
        ('>', Some('='), _) => (Tok::Ge, 2),
        ('<', Some('<'), _) => (Tok::Shl, 2),
        ('>', Some('>'), _) => (Tok::Shr, 2),
        ('&', Some('&'), _) => (Tok::AmpAmp, 2),
        ('|', Some('|'), _) => (Tok::PipePipe, 2),
        ('*', Some('*'), _) => (Tok::StarStar, 2),
        ('+', Some('+'), _) => (Tok::PlusPlus, 2),
        ('-', Some('-'), _) => (Tok::MinusMinus, 2),
        ('+', Some('='), _) => (Tok::PlusEq, 2),
        ('-', Some('='), _) => (Tok::MinusEq, 2),
        ('*', Some('='), _) => (Tok::StarEq, 2),
        ('/', Some('='), _) => (Tok::SlashEq, 2),
        ('%', Some('='), _) => (Tok::PercentEq, 2),
        ('(', _, _) => (Tok::LParen, 1),
        (')', _, _) => (Tok::RParen, 1),
        ('{', _, _) => (Tok::LBrace, 1),
        ('}', _, _) => (Tok::RBrace, 1),
        ('[', _, _) => (Tok::LBracket, 1),
        (']', _, _) => (Tok::RBracket, 1),
        (';', _, _) => (Tok::Semi, 1),
        (',', _, _) => (Tok::Comma, 1),
        ('.', _, _) => (Tok::Dot, 1),
        (':', _, _) => (Tok::Colon, 1),
        ('?', _, _) => (Tok::Question, 1),
        ('+', _, _) => (Tok::Plus, 1),
        ('-', _, _) => (Tok::Minus, 1),
        ('*', _, _) => (Tok::Star, 1),
        ('/', _, _) => (Tok::Slash, 1),
        ('%', _, _) => (Tok::Percent, 1),
        ('!', _, _) => (Tok::Bang, 1),
        ('~', _, _) => (Tok::Tilde, 1),
        ('&', _, _) => (Tok::Amp, 1),
        ('|', _, _) => (Tok::Pipe, 1),
        ('^', _, _) => (Tok::Caret, 1),
        ('=', _, _) => (Tok::Eq, 1),
        ('<', _, _) => (Tok::Lt, 1),
        ('>', _, _) => (Tok::Gt, 1),
        _ => {
            return Err(LexError::UnexpectedChar { ch: c0, pos: *pos });
        }
    };
    *pos += len;
    Ok(tok)
}
