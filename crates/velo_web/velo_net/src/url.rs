//! RFC 3986 / WHATWG URL parser, origin comparator, and relative URL resolver.

use std::fmt;
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum UrlError {
    #[error("empty URL")]
    Empty,
    #[error("unsupported or missing URL scheme: `{0}`")]
    InvalidScheme(String),
    #[error("missing host in URL: `{0}`")]
    MissingHost(String),
    #[error("invalid port in URL: `{0}`")]
    InvalidPort(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scheme {
    Http,
    Https,
}

impl Scheme {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }

    #[must_use]
    pub const fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }

    #[must_use]
    pub const fn is_secure(self) -> bool {
        matches!(self, Self::Https)
    }
}

/// Tuple origin (`scheme`, `host`, `port`) used by Same-Origin Policy, CORS, and Cookies.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Origin {
    pub scheme: Scheme,
    pub host: String,
    pub port: u16,
}

impl Origin {
    /// Serializes the ASCII origin (`https://example.com` or `http://127.0.0.1:8080`).
    #[must_use]
    pub fn serialize(&self) -> String {
        if self.port == self.scheme.default_port() {
            format!("{}://{}", self.scheme.as_str(), self.host)
        } else {
            format!("{}://{}:{}", self.scheme.as_str(), self.host, self.port)
        }
    }

    /// Returns `true` if two origins share the same registrable site (scheme + eTLD+1/host).
    #[must_use]
    pub fn is_same_site(&self, other: &Self) -> bool {
        if self.scheme != other.scheme {
            return false;
        }
        registrable_site(&self.host) == registrable_site(&other.host)
    }
}

/// Parsed absolute `http://` or `https://` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub scheme: Scheme,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
}

impl ParsedUrl {
    /// Parses an absolute `http://` or `https://` URL.
    pub fn parse(raw: &str) -> Result<Self, UrlError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(UrlError::Empty);
        }

        let (scheme, rest) = if let Some(r) = trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("HTTPS://"))
        {
            (Scheme::Https, r)
        } else if let Some(r) = trimmed
            .strip_prefix("http://")
            .or_else(|| trimmed.strip_prefix("HTTP://"))
        {
            (Scheme::Http, r)
        } else if let Some((s, r)) = trimmed.split_once("://") {
            let low = s.to_ascii_lowercase();
            match low.as_str() {
                "https" => (Scheme::Https, r),
                "http" => (Scheme::Http, r),
                _ => return Err(UrlError::InvalidScheme(low)),
            }
        } else {
            return Err(UrlError::InvalidScheme(trimmed.to_owned()));
        };

        let (without_frag, fragment) = match rest.split_once('#') {
            Some((before, f)) => (before, Some(f.to_owned())),
            None => (rest, None),
        };

        let (authority, path_and_query) = match without_frag.find(['/', '?']) {
            Some(idx) => (&without_frag[..idx], &without_frag[idx..]),
            None => (without_frag, ""),
        };

        // Strip optional userinfo (`user:pass@host`)
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
        if host_port.is_empty() {
            return Err(UrlError::MissingHost(trimmed.to_owned()));
        }

        let (host, port) = parse_host_port(host_port, scheme)?;

        let (raw_path, query) = match path_and_query.split_once('?') {
            Some((p, q)) => (p, Some(q.to_owned())),
            None => (path_and_query, None),
        };

        let path = if raw_path.is_empty() {
            String::from("/")
        } else if raw_path.starts_with('/') {
            normalize_dot_segments(raw_path)
        } else {
            normalize_dot_segments(&format!("/{raw_path}"))
        };

        Ok(Self {
            scheme,
            host,
            port,
            path,
            query,
            fragment,
        })
    }

    /// Resolves a relative or absolute reference (e.g. `Location` header) against `self`.
    pub fn resolve(&self, reference: &str) -> Result<Self, UrlError> {
        let r = reference.trim();
        if r.is_empty() {
            return Ok(self.clone());
        }
        // Only a leading `scheme:` makes the reference absolute. `/login?next=https://…`
        // is relative, and `mailto:` or `javascript:` must not turn into a path.
        if let Some(end) = r.find([':', '/', '?', '#'])
            && r[end..].starts_with(':')
            && r.starts_with(|c: char| c.is_ascii_alphabetic())
        {
            return Self::parse(r);
        }
        if let Some(scheme_rel) = r.strip_prefix("//") {
            return Self::parse(&format!("{}://{scheme_rel}", self.scheme.as_str()));
        }

        let (without_frag, fragment) = match r.split_once('#') {
            Some((b, f)) => (b, Some(f.to_owned())),
            None => (r, None),
        };
        if without_frag.is_empty() {
            let mut cloned = self.clone();
            cloned.fragment = fragment;
            return Ok(cloned);
        }
        if let Some(q) = without_frag.strip_prefix('?') {
            let mut cloned = self.clone();
            cloned.query = Some(q.to_owned());
            cloned.fragment = fragment;
            return Ok(cloned);
        }

        let (rel_path, query) = match without_frag.split_once('?') {
            Some((p, q)) => (p, Some(q.to_owned())),
            None => (without_frag, None),
        };

        let merged = if rel_path.starts_with('/') {
            rel_path.to_owned()
        } else {
            let base_dir = match self.path.rfind('/') {
                Some(idx) => &self.path[..=idx],
                None => "/",
            };
            format!("{base_dir}{rel_path}")
        };

        Ok(Self {
            scheme: self.scheme,
            host: self.host.clone(),
            port: self.port,
            path: normalize_dot_segments(&merged),
            query,
            fragment,
        })
    }

    #[must_use]
    pub fn origin(&self) -> Origin {
        Origin {
            scheme: self.scheme,
            host: self.host.clone(),
            port: self.port,
        }
    }

    /// Returns the `Host` header value (`host` or `host:port` when non-default).
    #[must_use]
    pub fn host_header(&self) -> String {
        if self.port == self.scheme.default_port() {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// Returns the HTTP request target (`path` + optional `?query`).
    #[must_use]
    pub fn path_and_query(&self) -> String {
        match &self.query {
            Some(q) => format!("{}?{q}", self.path),
            None => self.path.clone(),
        }
    }

    /// Returns the socket address string (`host:port`) for TCP connection.
    #[must_use]
    pub fn socket_addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    /// Returns the canonical URL string without fragment (suitable for HTTP cache keys).
    #[must_use]
    pub fn without_fragment(&self) -> String {
        format!("{}{}", self.origin().serialize(), self.path_and_query())
    }
}

impl fmt::Display for ParsedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.origin().serialize(), self.path_and_query())?;
        if let Some(frag) = &self.fragment {
            write!(f, "#{frag}")?;
        }
        Ok(())
    }
}

fn parse_host_port(host_port: &str, scheme: Scheme) -> Result<(String, u16), UrlError> {
    if let Some(rest) = host_port.strip_prefix('[') {
        // IPv6 literal `[::1]:8080`
        let (addr, after) = rest
            .split_once(']')
            .ok_or_else(|| UrlError::MissingHost(host_port.to_owned()))?;
        let port = if let Some(p_str) = after.strip_prefix(':') {
            p_str
                .parse::<u16>()
                .map_err(|_| UrlError::InvalidPort(p_str.to_owned()))?
        } else if after.is_empty() {
            scheme.default_port()
        } else {
            return Err(UrlError::InvalidPort(after.to_owned()));
        };
        return Ok((format!("[{}]", addr.to_ascii_lowercase()), port));
    }

    match host_port.rsplit_once(':') {
        Some((h, p_str)) if !p_str.is_empty() => {
            let port = p_str
                .parse::<u16>()
                .map_err(|_| UrlError::InvalidPort(p_str.to_owned()))?;
            if h.is_empty() {
                return Err(UrlError::MissingHost(host_port.to_owned()));
            }
            Ok((h.to_ascii_lowercase(), port))
        }
        Some((h, _)) => Ok((h.to_ascii_lowercase(), scheme.default_port())),
        None => Ok((host_port.to_ascii_lowercase(), scheme.default_port())),
    }
}

/// Normalizes `.` and `..` path segments per RFC 3986 §5.2.4.
fn normalize_dot_segments(path: &str) -> String {
    let trailing_slash = path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..");
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                let _ = stack.pop();
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        return String::from("/");
    }
    let mut out = String::with_capacity(path.len());
    for seg in &stack {
        out.push('/');
        out.push_str(seg);
    }
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    out
}

fn registrable_site(host: &str) -> String {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower == "localhost"
        || lower.starts_with('[')
        || lower.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return lower;
    }
    let parts: Vec<&str> = lower.split('.').collect();
    if parts.len() >= 2 {
        format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1])
    } else {
        lower
    }
}
