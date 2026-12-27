//! WHATWG Server-Sent Events (`text/event-stream`) incremental parser and streaming client
//! with `Last-Event-ID` support.

use crate::tls::build_tls_client_config;
use crate::url::ParsedUrl;
use rustls::pki_types::{CertificateDer, ServerName};
use std::collections::VecDeque;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

#[derive(Debug, Error)]
pub enum SseError {
    #[error("invalid SSE URL `{0}`")]
    InvalidUrl(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("SSE HTTP error: {0}")]
    Http(String),
}

/// A dispatched `text/event-stream` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event_type: String,
    pub data: String,
    pub id: String,
    pub retry_ms: Option<u64>,
}

/// Incremental WHATWG `text/event-stream` line-by-line parser.
#[derive(Debug, Default)]
pub struct SseParser {
    line_buf: String,
    event_type: String,
    data_lines: Vec<String>,
    last_event_id: String,
    retry_ms: Option<u64>,
    pending: VecDeque<SseEvent>,
}

impl SseParser {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn last_event_id(&self) -> &str {
        &self.last_event_id
    }

    #[must_use]
    pub const fn retry_ms(&self) -> Option<u64> {
        self.retry_ms
    }

    /// Feeds incoming UTF-8 stream bytes and extracts any completed `SseEvent`s.
    pub fn feed(&mut self, chunk: &str) -> Vec<SseEvent> {
        self.line_buf.push_str(chunk);
        while let Some((line, consumed)) = take_next_line(&self.line_buf) {
            let line_owned = line.to_owned();
            self.line_buf.drain(..consumed);
            self.process_line(&line_owned);
        }
        self.pending.drain(..).collect()
    }

    /// Flushes any buffered event at stream EOF.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        if !self.line_buf.is_empty() {
            let rem = std::mem::take(&mut self.line_buf);
            self.process_line(&rem);
        }
        self.dispatch_current();
        self.pending.drain(..).collect()
    }

    fn process_line(&mut self, line: &str) {
        if line.is_empty() {
            self.dispatch_current();
            return;
        }
        if line.starts_with(':') {
            return; // Comment line
        }
        let (field, value) = if let Some((f, v)) = line.split_once(':') {
            (f, v.strip_prefix(' ').unwrap_or(v))
        } else {
            (line, "")
        };
        match field {
            "event" => {
                value.clone_into(&mut self.event_type);
            }
            "data" => {
                self.data_lines.push(value.to_owned());
            }
            "id" => {
                if !value.contains('\0') {
                    value.clone_into(&mut self.last_event_id);
                }
            }
            "retry" => {
                if !value.is_empty()
                    && value.bytes().all(|b| b.is_ascii_digit())
                    && let Ok(ms) = value.parse::<u64>()
                {
                    self.retry_ms = Some(ms);
                }
            }
            _ => {}
        }
    }

    fn dispatch_current(&mut self) {
        if self.data_lines.is_empty() {
            self.event_type.clear();
            return;
        }
        let event_type = if self.event_type.is_empty() {
            String::from("message")
        } else {
            std::mem::take(&mut self.event_type)
        };
        let data = std::mem::take(&mut self.data_lines).join("\n");
        self.pending.push_back(SseEvent {
            event_type,
            data,
            id: self.last_event_id.clone(),
            retry_ms: self.retry_ms,
        });
    }
}

fn take_next_line(buf: &str) -> Option<(&str, usize)> {
    let bytes = buf.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            return Some((&buf[..idx], idx + 1));
        }
        if b == b'\r' {
            if bytes.get(idx + 1) == Some(&b'\n') {
                return Some((&buf[..idx], idx + 2));
            }
            if idx + 1 < bytes.len() {
                return Some((&buf[..idx], idx + 1));
            }
            // Wait for potential `\n` in next chunk
            return None;
        }
    }
    None
}

enum SseStream {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl SseStream {
    async fn read_some(&mut self, buf: &mut [u8]) -> Result<usize, std::io::Error> {
        match self {
            Self::Plain(s) => s.read(buf).await,
            Self::Tls(s) => s.read(buf).await,
        }
    }

    async fn write_all_flush(&mut self, data: &[u8]) -> Result<(), std::io::Error> {
        match self {
            Self::Plain(s) => {
                s.write_all(data).await?;
                s.flush().await
            }
            Self::Tls(s) => {
                s.write_all(data).await?;
                s.flush().await
            }
        }
    }
}

/// Async streaming Server-Sent Events (`EventSource`) client.
pub struct SseClient {
    stream: SseStream,
    parser: SseParser,
    queued: VecDeque<SseEvent>,
    raw_buf: Vec<u8>,
    chunked: bool,
    eof: bool,
}

impl SseClient {
    /// Connects to an `http://` or `https://` SSE endpoint, optionally sending `Last-Event-ID`.
    pub async fn connect(
        url: &str,
        last_event_id: Option<&str>,
        extra_headers: &[(String, String)],
        extra_roots: &[CertificateDer<'static>],
    ) -> Result<Self, SseError> {
        let parsed = ParsedUrl::parse(url).map_err(|_| SseError::InvalidUrl(url.to_owned()))?;
        let is_tls = parsed.scheme.is_secure();
        let tcp = TcpStream::connect((parsed.host.as_str(), parsed.port)).await?;
        let mut stream = if is_tls {
            let cfg = build_tls_client_config(extra_roots, &[b"http/1.1"]);
            let connector = TlsConnector::from(cfg);
            let sni = ServerName::try_from(parsed.host.clone())
                .map_err(|_| SseError::InvalidUrl(url.to_owned()))?;
            let tls = connector.connect(sni, tcp).await?;
            SseStream::Tls(Box::new(tls))
        } else {
            SseStream::Plain(tcp)
        };

        let mut target = parsed.path.clone();
        if let Some(q) = &parsed.query {
            target.push('?');
            target.push_str(q);
        }
        let host_hdr = if parsed.port == parsed.scheme.default_port() {
            parsed.host.clone()
        } else {
            format!("{}:{}", parsed.host, parsed.port)
        };
        let mut req = format!(
            "GET {target} HTTP/1.1\r\nHost: {host_hdr}\r\nAccept: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n"
        );
        if let Some(id) = last_event_id
            && !id.is_empty()
        {
            req.push_str("Last-Event-ID: ");
            req.push_str(id);
            req.push_str("\r\n");
        }
        for (k, v) in extra_headers {
            req.push_str(k);
            req.push_str(": ");
            req.push_str(v);
            req.push_str("\r\n");
        }
        req.push_str("\r\n");
        stream.write_all_flush(req.as_bytes()).await?;

        let mut raw = Vec::with_capacity(1024);
        let mut tmp = [0_u8; 1024];
        let head_end = loop {
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
            let n = stream.read_some(&mut tmp).await?;
            if n == 0 {
                return Err(SseError::Http(String::from(
                    "unexpected EOF in SSE headers",
                )));
            }
            raw.extend_from_slice(&tmp[..n]);
        };

        let head_str = String::from_utf8_lossy(&raw[..head_end]);
        let mut lines = head_str.split("\r\n");
        let status_line = lines.next().unwrap_or("");
        if !status_line.contains(" 200 ") && !status_line.ends_with(" 200") {
            return Err(SseError::Http(format!("unexpected status `{status_line}`")));
        }

        let mut chunked = false;
        let mut has_event_stream_ct = false;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                let kl = k.trim().to_ascii_lowercase();
                let vl = v.trim().to_ascii_lowercase();
                if kl == "transfer-encoding" && vl.contains("chunked") {
                    chunked = true;
                } else if kl == "content-type" && vl.starts_with("text/event-stream") {
                    has_event_stream_ct = true;
                }
            }
        }
        if !has_event_stream_ct {
            return Err(SseError::Http(String::from(
                "missing Content-Type: text/event-stream",
            )));
        }

        let mut parser = SseParser::new();
        if let Some(id) = last_event_id {
            id.clone_into(&mut parser.last_event_id);
        }
        let leftover = raw[head_end + 4..].to_vec();
        let mut client = Self {
            stream,
            parser,
            queued: VecDeque::new(),
            raw_buf: leftover,
            chunked,
            eof: false,
        };
        client.drain_raw_buffer();
        Ok(client)
    }

    #[must_use]
    pub fn last_event_id(&self) -> &str {
        self.parser.last_event_id()
    }

    /// Reads the next `SseEvent` from the stream, returning `Ok(None)` cleanly at EOF.
    pub async fn next_event(&mut self) -> Result<Option<SseEvent>, SseError> {
        loop {
            if let Some(ev) = self.queued.pop_front() {
                return Ok(Some(ev));
            }
            if self.eof {
                return Ok(None);
            }
            let mut tmp = [0_u8; 2048];
            let n = self.stream.read_some(&mut tmp).await?;
            if n == 0 {
                self.eof = true;
                for ev in self.parser.finish() {
                    self.queued.push_back(ev);
                }
                return Ok(self.queued.pop_front());
            }
            self.raw_buf.extend_from_slice(&tmp[..n]);
            self.drain_raw_buffer();
        }
    }

    fn drain_raw_buffer(&mut self) {
        if !self.chunked {
            let chunk = String::from_utf8_lossy(&self.raw_buf).into_owned();
            self.raw_buf.clear();
            for ev in self.parser.feed(&chunk) {
                self.queued.push_back(ev);
            }
            return;
        }

        // Incremental HTTP/1.1 chunked decoding
        while let Some(crlf) = self.raw_buf.windows(2).position(|w| w == b"\r\n") {
            let size_hex = String::from_utf8_lossy(&self.raw_buf[..crlf]);
            let clean_hex = size_hex.split(';').next().unwrap_or("").trim();
            let Ok(chunk_len) = usize::from_str_radix(clean_hex, 16) else {
                self.eof = true;
                break;
            };
            if chunk_len == 0 {
                self.eof = true;
                self.raw_buf.clear();
                for ev in self.parser.finish() {
                    self.queued.push_back(ev);
                }
                break;
            }
            let total_needed = crlf + 2 + chunk_len + 2;
            if self.raw_buf.len() < total_needed {
                break;
            }
            let text =
                String::from_utf8_lossy(&self.raw_buf[crlf + 2..crlf + 2 + chunk_len]).into_owned();
            self.raw_buf.drain(..total_needed);
            for ev in self.parser.feed(&text) {
                self.queued.push_back(ev);
            }
        }
    }
}
