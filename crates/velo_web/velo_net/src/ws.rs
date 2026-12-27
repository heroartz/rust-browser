//! RFC 6455 WebSocket client supporting `ws://` and `wss://` (TLS 1.2/1.3),
//! masked client frames, fragmented message reassembly, automatic `Ping` -> `Pong`,
//! and graceful `Close` handshake.

use crate::tls::build_tls_client_config;
use crate::url::ParsedUrl;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use ring::digest::{Context, SHA1_FOR_LEGACY_USE_ONLY};
use ring::rand::{SecureRandom, SystemRandom};
use rustls::pki_types::{CertificateDer, ServerName};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum WsError {
    #[error("invalid WebSocket URL `{0}`")]
    InvalidUrl(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("WebSocket handshake failed: {0}")]
    Handshake(String),
    #[error("WebSocket protocol error: {0}")]
    Protocol(String),
    #[error("WebSocket connection closed")]
    Closed,
}

/// Decoded RFC 6455 WebSocket message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsMessage {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<(u16, String)>),
}

enum WsStream {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl WsStream {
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

/// Async RFC 6455 WebSocket client connection.
pub struct WebSocketClient {
    stream: WsStream,
    read_buf: Vec<u8>,
    rng: SystemRandom,
    closed: bool,
    negotiated_protocol: Option<String>,
}

impl WebSocketClient {
    /// Connects to a `ws://` or `wss://` endpoint.
    pub async fn connect(url: &str) -> Result<Self, WsError> {
        Self::connect_with_options(url, &[], &[], &[]).await
    }

    /// Connects to a `ws://` or `wss://` endpoint with optional subprotocols, extra headers, and custom TLS roots.
    pub async fn connect_with_options(
        url: &str,
        protocols: &[String],
        extra_headers: &[(String, String)],
        extra_roots: &[CertificateDer<'static>],
    ) -> Result<Self, WsError> {
        let (is_tls, http_equiv) = if let Some(rest) = url
            .strip_prefix("wss://")
            .or_else(|| url.strip_prefix("WSS://"))
        {
            (true, format!("https://{rest}"))
        } else if let Some(rest) = url
            .strip_prefix("ws://")
            .or_else(|| url.strip_prefix("WS://"))
        {
            (false, format!("http://{rest}"))
        } else {
            return Err(WsError::InvalidUrl(url.to_owned()));
        };

        let parsed =
            ParsedUrl::parse(&http_equiv).map_err(|_| WsError::InvalidUrl(url.to_owned()))?;
        let tcp = TcpStream::connect((parsed.host.as_str(), parsed.port)).await?;
        let mut stream = if is_tls {
            let cfg = build_tls_client_config(extra_roots, &[b"http/1.1"]);
            let connector = TlsConnector::from(cfg);
            let sni = ServerName::try_from(parsed.host.clone())
                .map_err(|_| WsError::InvalidUrl(url.to_owned()))?;
            let tls = connector.connect(sni, tcp).await?;
            WsStream::Tls(Box::new(tls))
        } else {
            WsStream::Plain(tcp)
        };

        let rng = SystemRandom::new();
        let mut key_bytes = [0_u8; 16];
        rng.fill(&mut key_bytes)
            .map_err(|_| WsError::Handshake(String::from("CSPRNG failure")))?;
        let sec_key = BASE64.encode(key_bytes);

        let mut target = parsed.path.clone();
        if let Some(q) = &parsed.query {
            target.push('?');
            target.push_str(q);
        }
        let default_port = if is_tls { 443 } else { 80 };
        let host_hdr = if parsed.port == default_port {
            parsed.host.clone()
        } else {
            format!("{}:{}", parsed.host, parsed.port)
        };

        let mut req = format!(
            "GET {target} HTTP/1.1\r\nHost: {host_hdr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {sec_key}\r\nSec-WebSocket-Version: 13\r\n"
        );
        if !protocols.is_empty() {
            req.push_str("Sec-WebSocket-Protocol: ");
            req.push_str(&protocols.join(", "));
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

        // Read HTTP 101 response headers (keeping any trailing bytes as initial WebSocket frame bytes)
        let mut raw = Vec::with_capacity(1024);
        let mut tmp = [0_u8; 1024];
        let header_end = loop {
            if let Some(pos) = find_crlf_crlf(&raw) {
                break pos;
            }
            if raw.len() > 64 * 1024 {
                return Err(WsError::Handshake(String::from(
                    "response headers too large",
                )));
            }
            let n = stream.read_some(&mut tmp).await?;
            if n == 0 {
                return Err(WsError::Handshake(String::from(
                    "unexpected EOF in handshake",
                )));
            }
            raw.extend_from_slice(&tmp[..n]);
        };

        let head_str = String::from_utf8_lossy(&raw[..header_end]);
        let mut lines = head_str.split("\r\n");
        let status_line = lines.next().unwrap_or("");
        if !status_line.contains(" 101 ") && !status_line.ends_with(" 101") {
            return Err(WsError::Handshake(format!(
                "expected HTTP 101 Switching Protocols, got `{status_line}`"
            )));
        }

        let expected_accept = compute_accept_key(&sec_key);
        let mut got_accept = None;
        let mut negotiated_protocol = None;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                let kl = k.trim().to_ascii_lowercase();
                let vt = v.trim();
                if kl == "sec-websocket-accept" {
                    got_accept = Some(vt.to_owned());
                } else if kl == "sec-websocket-protocol" {
                    negotiated_protocol = Some(vt.to_owned());
                }
            }
        }
        if got_accept.as_deref() != Some(expected_accept.as_str()) {
            return Err(WsError::Handshake(String::from(
                "invalid Sec-WebSocket-Accept header",
            )));
        }

        let leftover = raw[header_end + 4..].to_vec();
        Ok(Self {
            stream,
            read_buf: leftover,
            rng,
            closed: false,
            negotiated_protocol,
        })
    }

    #[must_use]
    pub fn protocol(&self) -> Option<&str> {
        self.negotiated_protocol.as_deref()
    }

    /// Sends a UTF-8 text message (opcode `0x1`, masked).
    pub async fn send_text(&mut self, text: &str) -> Result<(), WsError> {
        self.send_frame(0x1, text.as_bytes()).await
    }

    /// Sends a binary message (opcode `0x2`, masked).
    pub async fn send_binary(&mut self, data: &[u8]) -> Result<(), WsError> {
        self.send_frame(0x2, data).await
    }

    /// Sends a `Ping` control frame (opcode `0x9`, masked).
    pub async fn send_ping(&mut self, payload: &[u8]) -> Result<(), WsError> {
        self.send_frame(0x9, payload).await
    }

    /// Sends a `Pong` control frame (opcode `0xA`, masked).
    pub async fn send_pong(&mut self, payload: &[u8]) -> Result<(), WsError> {
        self.send_frame(0xA, payload).await
    }

    /// Sends a `Close` control frame (opcode `0x8`) with optional status code and reason.
    pub async fn send_close(&mut self, code: Option<u16>, reason: &str) -> Result<(), WsError> {
        if self.closed {
            return Ok(());
        }
        let mut payload = Vec::new();
        if let Some(c) = code {
            payload.extend_from_slice(&c.to_be_bytes());
            payload.extend_from_slice(reason.as_bytes());
        }
        self.closed = true;
        self.send_frame(0x8, &payload).await
    }

    async fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), WsError> {
        let mut mask = [0_u8; 4];
        self.rng
            .fill(&mut mask)
            .map_err(|_| WsError::Protocol(String::from("CSPRNG failure")))?;
        let frame = encode_client_frame(opcode, payload, mask);
        self.stream.write_all_flush(&frame).await?;
        Ok(())
    }

    async fn ensure_buffered(&mut self, needed: usize) -> Result<(), WsError> {
        while self.read_buf.len() < needed {
            let mut tmp = [0_u8; 4096];
            let n = self.stream.read_some(&mut tmp).await?;
            if n == 0 {
                return Err(WsError::Closed);
            }
            self.read_buf.extend_from_slice(&tmp[..n]);
        }
        Ok(())
    }

    /// Reads one complete RFC 6455 frame in a cancellation-safe manner (bytes are only
    /// drained from `self.read_buf` once the full frame header and payload have arrived).
    async fn read_one_frame(&mut self) -> Result<(bool, u8, Vec<u8>), WsError> {
        self.ensure_buffered(2).await?;
        let fin = (self.read_buf[0] & 0x80) != 0;
        let opcode = self.read_buf[0] & 0x0F;
        let masked = (self.read_buf[1] & 0x80) != 0;
        let len_tag = self.read_buf[1] & 0x7F;

        let (len, mut cursor) = if len_tag == 126 {
            self.ensure_buffered(4).await?;
            let l = u64::from(u16::from_be_bytes([self.read_buf[2], self.read_buf[3]]));
            (l, 4usize)
        } else if len_tag == 127 {
            self.ensure_buffered(10).await?;
            let l = u64::from_be_bytes([
                self.read_buf[2],
                self.read_buf[3],
                self.read_buf[4],
                self.read_buf[5],
                self.read_buf[6],
                self.read_buf[7],
                self.read_buf[8],
                self.read_buf[9],
            ]);
            (l, 10usize)
        } else {
            (u64::from(len_tag), 2usize)
        };

        if len as usize > MAX_FRAME_BYTES {
            return Err(WsError::Protocol(String::from("frame exceeds size limit")));
        }

        let mask_key = if masked {
            self.ensure_buffered(cursor + 4).await?;
            let m = [
                self.read_buf[cursor],
                self.read_buf[cursor + 1],
                self.read_buf[cursor + 2],
                self.read_buf[cursor + 3],
            ];
            cursor += 4;
            Some(m)
        } else {
            None
        };

        let payload_len = len as usize;
        let total = cursor + payload_len;
        self.ensure_buffered(total).await?;

        let mut payload = self.read_buf[cursor..total].to_vec();
        self.read_buf.drain(..total);

        if let Some(m) = mask_key {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= m[i & 3];
            }
        }
        Ok((fin, opcode, payload))
    }

    /// Reads the next complete message, reassembling fragmented frames and automatically
    /// answering server `Ping` frames with `Pong`.
    pub async fn recv(&mut self) -> Result<WsMessage, WsError> {
        let mut frag_opcode: Option<u8> = None;
        let mut frag_payload: Vec<u8> = Vec::new();

        loop {
            let (fin, opcode, payload) = self.read_one_frame().await?;

            match opcode {
                // Control frames may be interleaved inside fragmented messages
                0x9 => {
                    // Ping -> reply with Pong immediately and keep listening (or surface Pong)
                    self.send_pong(&payload).await?;
                    if frag_opcode.is_none() {
                        return Ok(WsMessage::Ping(payload));
                    }
                }
                0xA => {
                    if frag_opcode.is_none() {
                        return Ok(WsMessage::Pong(payload));
                    }
                }
                0x8 => {
                    let close_info = if payload.len() >= 2 {
                        let code = u16::from_be_bytes([payload[0], payload[1]]);
                        let reason = String::from_utf8_lossy(&payload[2..]).into_owned();
                        Some((code, reason))
                    } else {
                        None
                    };
                    if !self.closed {
                        let _ = self
                            .send_close(close_info.as_ref().map(|(c, _)| *c), "")
                            .await;
                    }
                    return Ok(WsMessage::Close(close_info));
                }
                0x1 | 0x2 => {
                    if fin {
                        return finish_data_message(opcode, payload);
                    }
                    frag_opcode = Some(opcode);
                    frag_payload = payload;
                }
                0x0 => {
                    let Some(orig_op) = frag_opcode else {
                        return Err(WsError::Protocol(String::from(
                            "unexpected continuation frame",
                        )));
                    };
                    frag_payload.extend_from_slice(&payload);
                    if frag_payload.len() > MAX_FRAME_BYTES {
                        return Err(WsError::Protocol(String::from(
                            "reassembled message exceeds size limit",
                        )));
                    }
                    if fin {
                        let complete = std::mem::take(&mut frag_payload);
                        return finish_data_message(orig_op, complete);
                    }
                }
                other => {
                    return Err(WsError::Protocol(format!("unsupported opcode 0x{other:x}")));
                }
            }
        }
    }
}

fn finish_data_message(opcode: u8, data: Vec<u8>) -> Result<WsMessage, WsError> {
    if opcode == 0x1 {
        let s = String::from_utf8(data)
            .map_err(|_| WsError::Protocol(String::from("invalid UTF-8 in text frame")))?;
        Ok(WsMessage::Text(s))
    } else {
        Ok(WsMessage::Binary(data))
    }
}

/// Computes RFC 6455 `Sec-WebSocket-Accept` using `ring`'s SHA-1 + Base64.
#[must_use]
pub fn compute_accept_key(sec_websocket_key: &str) -> String {
    let mut ctx = Context::new(&SHA1_FOR_LEGACY_USE_ONLY);
    ctx.update(sec_websocket_key.as_bytes());
    ctx.update(WS_GUID.as_bytes());
    let digest = ctx.finish();
    BASE64.encode(digest.as_ref())
}

/// Encodes a single masked RFC 6455 client frame.
#[must_use]
pub fn encode_client_frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let len = payload.len();
    let mut out = Vec::with_capacity(len + 14);
    out.push(0x80 | (opcode & 0x0F));
    if len < 126 {
        out.push(0x80 | (len as u8));
    } else if u16::try_from(len).is_ok() {
        out.push(0x80 | 0x7E);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        out.push(b ^ mask[i & 3]);
    }
    out
}

/// Encodes a single unmasked server frame (useful for loopback test servers).
#[must_use]
pub fn encode_server_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
    let len = payload.len();
    let mut out = Vec::with_capacity(len + 10);
    out.push(if fin { 0x80 } else { 0x00 } | (opcode & 0x0F));
    if len < 126 {
        out.push(len as u8);
    } else if u16::try_from(len).is_ok() {
        out.push(126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

/// Helper to read one client-masked frame from any async reader (useful in test servers).
pub async fn read_single_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<(bool, u8, Vec<u8>), WsError> {
    let mut hdr = [0_u8; 2];
    reader.read_exact(&mut hdr).await?;
    let fin = (hdr[0] & 0x80) != 0;
    let opcode = hdr[0] & 0x0F;
    let masked = (hdr[1] & 0x80) != 0;
    let mut len = u64::from(hdr[1] & 0x7F);
    if len == 126 {
        let mut ext = [0_u8; 2];
        reader.read_exact(&mut ext).await?;
        len = u64::from(u16::from_be_bytes(ext));
    } else if len == 127 {
        let mut ext = [0_u8; 8];
        reader.read_exact(&mut ext).await?;
        len = u64::from_be_bytes(ext);
    }
    let mask = if masked {
        let mut m = [0_u8; 4];
        reader.read_exact(&mut m).await?;
        Some(m)
    } else {
        None
    };
    let mut payload = vec![0_u8; len as usize];
    if len > 0 {
        reader.read_exact(&mut payload).await?;
    }
    if let Some(m) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i & 3];
        }
    }
    Ok((fin, opcode, payload))
}

/// Helper to accept a plain TCP WebSocket handshake in tests.
pub async fn accept_plain_handshake<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
) -> Result<String, WsError> {
    let mut raw = Vec::new();
    let mut tmp = [0_u8; 1024];
    let head_end = loop {
        if let Some(pos) = find_crlf_crlf(&raw) {
            break pos;
        }
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Err(WsError::Closed);
        }
        raw.extend_from_slice(&tmp[..n]);
    };
    let req = String::from_utf8_lossy(&raw[..head_end]);
    let mut key = None;
    for line in req.split("\r\n") {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("sec-websocket-key")
        {
            key = Some(v.trim().to_owned());
        }
    }
    let sec_key = key.ok_or_else(|| WsError::Handshake(String::from("missing client key")))?;
    let accept = compute_accept_key(&sec_key);
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await?;
    Ok(req.into_owned())
}

fn find_crlf_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}
