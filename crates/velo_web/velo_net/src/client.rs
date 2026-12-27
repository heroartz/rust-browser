//! Pure-Rust async HTTP/1.1 + HTTP/2 (RFC 9113) client with DNS, TLS 1.3 (`rustls`),
//! gzip/deflate/brotli decoding, redirects, `Range`/`206`, Cookies, CORS, Cache, and Adblock.

use crate::cache::{CacheLookup, HttpCache};
use crate::cookie::{CookieContext, CookieJar};
use crate::cors::{
    CorsError, CredentialsMode, RequestMode, compute_sec_fetch_site, find_header_ci,
    needs_preflight, non_safelisted_header_names, validate_cors_response,
    validate_preflight_response,
};
use crate::encoding::{EncodingError, decode_body};
use crate::tls::build_tls_client_config;
use crate::url::{Origin, ParsedUrl, Scheme, UrlError};
use bytes::Bytes;
mod http3;
use rustls::pki_types::{CertificateDer, ServerName};
use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use velo_adblock::{AdblockEngine, BlockDecision};

const MAX_REDIRECTS: usize = 20;
const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) VeloWeb/0.1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpVersion {
    Http11,
    Http2,
    Http3,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end: Option<u64>,
}

impl ByteRange {
    #[must_use]
    pub fn to_header_value(&self) -> String {
        match self.end {
            Some(e) => format!("bytes={}-{e}", self.start),
            None => format!("bytes={}-", self.start),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentRange {
    pub start: u64,
    pub end: u64,
    pub total: Option<u64>,
}

impl ContentRange {
    /// Parses `Content-Range: bytes 0-99/500` or `bytes 0-99/*`.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let rest = raw.trim().strip_prefix("bytes ")?;
        let (range_part, total_part) = rest.split_once('/')?;
        let (s, e) = range_part.split_once('-')?;
        let start = s.trim().parse::<u64>().ok()?;
        let end = e.trim().parse::<u64>().ok()?;
        let total = if total_part.trim() == "*" {
            None
        } else {
            Some(total_part.trim().parse::<u64>().ok()?)
        };
        Some(Self { start, end, total })
    }
}

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: String,
    pub url: ParsedUrl,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub initiator_origin: Option<Origin>,
    pub mode: RequestMode,
    pub credentials: CredentialsMode,
    pub range: Option<ByteRange>,
    pub resource_type: String,
    pub bypass_cache: bool,
    pub force_h2c: bool,
    pub timeout: Duration,
}

impl HttpRequest {
    pub fn get(url: &str) -> Result<Self, NetError> {
        Ok(Self {
            method: String::from("GET"),
            url: ParsedUrl::parse(url)?,
            headers: Vec::new(),
            body: Vec::new(),
            initiator_origin: None,
            mode: RequestMode::Navigate,
            credentials: CredentialsMode::Include,
            range: None,
            resource_type: String::from("document"),
            bypass_cache: false,
            force_h2c: false,
            timeout: Duration::from_secs(15),
        })
    }
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub version: HttpVersion,
    pub final_url: ParsedUrl,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub content_range: Option<ContentRange>,
    pub from_cache: bool,
    pub redirect_count: usize,
}

impl HttpResponse {
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        find_header_ci(&self.headers, name)
    }
}

#[derive(Debug, Error)]
pub enum NetError {
    #[error("URL error: {0}")]
    Url(#[from] UrlError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TLS error: {0}")]
    Tls(String),
    #[error("HTTP/1.1 protocol error: {0}")]
    Http1Protocol(String),
    #[error("HTTP/2 protocol error: {0}")]
    Http2Protocol(String),
    #[error("content decoding error: {0}")]
    Encoding(#[from] EncodingError),
    #[error("CORS error: {0}")]
    Cors(#[from] CorsError),
    #[error("request blocked by Velo Adblock shield: `{0}`")]
    BlockedByAdblock(String),
    #[error("redirect limit exceeded ({0} hops)")]
    TooManyRedirects(usize),
    #[error("redirect loop detected at `{0}`")]
    RedirectLoop(String),
    #[error("request timed out")]
    Timeout,
}

/// Pure-Rust HTTP/1.1 + HTTP/2 client with Cookies, CORS, Cache, TLS 1.3, and Adblock hook.
pub struct HttpClient {
    alternatives: http3::Alternatives,
    tls_config: Arc<rustls::ClientConfig>,
    cookies: Arc<CookieJar>,
    cache: Arc<HttpCache>,
    adblock: Option<Arc<AdblockEngine>>,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpClient {
    #[must_use]
    pub fn new() -> Self {
        Self {
            alternatives: http3::Alternatives::default(),
            tls_config: build_tls_client_config(&[], &[b"h2", b"http/1.1"]),
            cookies: Arc::new(CookieJar::in_memory()),
            cache: Arc::new(HttpCache::default()),
            adblock: None,
        }
    }

    #[must_use]
    pub fn with_extra_root_certs(mut self, extra_roots: &[CertificateDer<'static>]) -> Self {
        self.tls_config = build_tls_client_config(extra_roots, &[b"h2", b"http/1.1"]);
        self
    }

    #[must_use]
    pub fn with_cookie_jar(mut self, cookies: Arc<CookieJar>) -> Self {
        self.cookies = cookies;
        self
    }

    #[must_use]
    pub fn with_cache(mut self, cache: Arc<HttpCache>) -> Self {
        self.cache = cache;
        self
    }

    #[must_use]
    pub fn with_adblock(mut self, adblock: Arc<AdblockEngine>) -> Self {
        self.adblock = Some(adblock);
        self
    }

    #[must_use]
    pub fn cookies(&self) -> &Arc<CookieJar> {
        &self.cookies
    }

    #[must_use]
    pub fn cache(&self) -> &Arc<HttpCache> {
        &self.cache
    }

    /// Executes an HTTP/1.1 or HTTP/2 request with full redirect, cookie, cache, CORS,
    /// Range/206, gzip/deflate/br decoding, and Adblock enforcement.
    pub async fn fetch(&self, req: HttpRequest) -> Result<HttpResponse, NetError> {
        self.fetch_inner(req, false).await
    }
    async fn fetch_inner(
        &self,
        mut req: HttpRequest,
        prefer_h3: bool,
    ) -> Result<HttpResponse, NetError> {
        let mut visited_urls: HashSet<String> = HashSet::new();
        let mut redirect_count = 0_usize;

        loop {
            let url_str = req.url.without_fragment();
            if let Some(ab) = &self.adblock {
                let source = req
                    .initiator_origin
                    .as_ref()
                    .map_or_else(String::new, Origin::serialize);
                if ab.check_request(&url_str, &source, &req.resource_type) == BlockDecision::Block {
                    return Err(NetError::BlockedByAdblock(url_str));
                }
            }

            let target_origin = req.url.origin();
            let is_cross_origin = req
                .initiator_origin
                .as_ref()
                .is_some_and(|init| init != &target_origin);

            // CORS Preflight (`OPTIONS`) when required
            if req.mode == RequestMode::Cors
                && is_cross_origin
                && needs_preflight(&req.method, &req.headers)
                && let Some(init_origin) = &req.initiator_origin
            {
                let req_hdrs = non_safelisted_header_names(&req.headers);
                self.run_cors_preflight(&req, init_origin, &req_hdrs)
                    .await?;
            }

            let range_hdr = req.range.as_ref().map(ByteRange::to_header_value);
            let is_get = req.method.eq_ignore_ascii_case("GET");

            // HTTP Cache lookup (GET only)
            let mut stale_for_reval = None;
            if is_get && !req.bypass_cache {
                match self
                    .cache
                    .lookup(&url_str, &req.headers, range_hdr.as_deref())
                {
                    CacheLookup::Fresh(hit) => {
                        let content_range = find_header_ci(&hit.headers, "content-range")
                            .and_then(ContentRange::parse);
                        return Ok(HttpResponse {
                            status: hit.status,
                            version: HttpVersion::Http11,
                            final_url: req.url,
                            headers: hit.headers,
                            body: hit.body,
                            content_range,
                            from_cache: true,
                            redirect_count,
                        });
                    }
                    CacheLookup::Stale(stale) => {
                        stale_for_reval = Some(stale);
                    }
                    CacheLookup::Miss => {}
                }
            }

            // Build wire headers
            let mut wire_headers = req.headers.clone();
            if find_header_ci(&wire_headers, "user-agent").is_none() {
                wire_headers.push((String::from("user-agent"), String::from(DEFAULT_USER_AGENT)));
            }
            if find_header_ci(&wire_headers, "accept-encoding").is_none() {
                wire_headers.push((
                    String::from("accept-encoding"),
                    String::from("gzip, deflate, br, zstd"),
                ));
            }
            if let Some(r_val) = &range_hdr
                && find_header_ci(&wire_headers, "range").is_none()
            {
                wire_headers.push((String::from("range"), r_val.clone()));
            }
            if let Some(init) = &req.initiator_origin
                && is_cross_origin
                && find_header_ci(&wire_headers, "origin").is_none()
            {
                wire_headers.push((String::from("origin"), init.serialize()));
            }
            wire_headers.push((
                String::from("sec-fetch-site"),
                String::from(compute_sec_fetch_site(
                    req.initiator_origin.as_ref(),
                    &target_origin,
                )),
            ));
            wire_headers.push((
                String::from("sec-fetch-mode"),
                String::from(req.mode.as_sec_fetch_mode()),
            ));
            wire_headers.push((String::from("sec-fetch-dest"), req.resource_type.clone()));

            if let Some(stale) = &stale_for_reval {
                if let Some(etag) = &stale.etag {
                    wire_headers.push((String::from("if-none-match"), etag.clone()));
                }
                if let Some(lm) = &stale.last_modified {
                    wire_headers.push((String::from("if-modified-since"), lm.clone()));
                }
            }

            // Attach Cookies according to CredentialsMode + SameSite
            let send_cookies = match req.credentials {
                CredentialsMode::Omit => false,
                CredentialsMode::SameOrigin => !is_cross_origin,
                CredentialsMode::Include => true,
            };
            if send_cookies {
                let is_same_site = req
                    .initiator_origin
                    .as_ref()
                    .is_none_or(|init| init.is_same_site(&target_origin));
                let cookie_ctx = if req.mode == RequestMode::Navigate {
                    CookieContext::http_navigation(is_same_site)
                } else {
                    CookieContext::subresource(is_same_site)
                };
                if let Some(cookie_val) = self.cookies.cookie_header_for(&req.url, cookie_ctx) {
                    wire_headers.push((String::from("cookie"), cookie_val));
                }
            }

            // Send single wire request (TLS ALPN h2 / HTTP/1.1 / h2c)
            let raw = tokio::time::timeout(
                req.timeout,
                self.negotiated_wire(
                    prefer_h3,
                    req.timeout,
                    &req.method,
                    &req.url,
                    &wire_headers,
                    &req.body,
                    req.force_h2c,
                ),
            )
            .await
            .map_err(|_| NetError::Timeout)??;

            // Process Set-Cookie headers
            if send_cookies {
                for (k, v) in &raw.headers {
                    if k.eq_ignore_ascii_case("set-cookie") {
                        self.cookies.store_set_cookie(&req.url, v);
                    }
                }
            }

            // Handle 304 Not Modified revalidation
            if raw.status == 304
                && stale_for_reval.is_some()
                && let Some(refreshed) =
                    self.cache
                        .refresh_on_304(&url_str, range_hdr.as_deref(), &raw.headers)
            {
                let content_range = find_header_ci(&refreshed.headers, "content-range")
                    .and_then(ContentRange::parse);
                return Ok(HttpResponse {
                    status: refreshed.status,
                    version: raw.version,
                    final_url: req.url,
                    headers: refreshed.headers,
                    body: refreshed.body,
                    content_range,
                    from_cache: true,
                    redirect_count,
                });
            }

            // Handle HTTP redirects (301, 302, 303, 307, 308)
            if matches!(raw.status, 301 | 302 | 303 | 307 | 308)
                && let Some(location) = find_header_ci(&raw.headers, "location")
            {
                redirect_count += 1;
                if redirect_count > MAX_REDIRECTS {
                    return Err(NetError::TooManyRedirects(MAX_REDIRECTS));
                }
                visited_urls.insert(url_str);
                let next_url = req.url.resolve(location)?;
                let next_key = next_url.without_fragment();
                if visited_urls.contains(&next_key) {
                    return Err(NetError::RedirectLoop(next_key));
                }

                let next_cross = next_url.origin() != target_origin;
                if next_cross {
                    req.headers
                        .retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
                }
                if raw.status == 303
                    || ((raw.status == 301 || raw.status == 302)
                        && req.method.eq_ignore_ascii_case("POST"))
                {
                    req.method = String::from("GET");
                    req.body.clear();
                }
                req.url = next_url;
                continue;
            }

            // Enforce CORS on final cross-origin response
            if req.mode == RequestMode::Cors
                && is_cross_origin
                && let Some(init_origin) = &req.initiator_origin
            {
                validate_cors_response(init_origin, req.credentials, &raw.headers)?;
            }

            // Decode Content-Encoding (`gzip`, `deflate`, `br`)
            let content_enc = find_header_ci(&raw.headers, "content-encoding");
            let decoded_body = decode_body(&raw.body, content_enc)?;
            let content_range =
                find_header_ci(&raw.headers, "content-range").and_then(ContentRange::parse);

            if is_get && !req.bypass_cache {
                self.cache.store(
                    &url_str,
                    &req.headers,
                    range_hdr.as_deref(),
                    raw.status,
                    &raw.headers,
                    &decoded_body,
                );
            }

            return Ok(HttpResponse {
                status: raw.status,
                version: raw.version,
                final_url: req.url,
                headers: raw.headers,
                body: decoded_body,
                content_range,
                from_cache: false,
                redirect_count,
            });
        }
    }

    async fn run_cors_preflight(
        &self,
        req: &HttpRequest,
        init_origin: &Origin,
        requested_headers: &[String],
    ) -> Result<(), NetError> {
        let mut preflight_headers = vec![
            (String::from("origin"), init_origin.serialize()),
            (
                String::from("access-control-request-method"),
                req.method.to_ascii_uppercase(),
            ),
            (String::from("user-agent"), String::from(DEFAULT_USER_AGENT)),
        ];
        if !requested_headers.is_empty() {
            preflight_headers.push((
                String::from("access-control-request-headers"),
                requested_headers.join(", "),
            ));
        }

        let raw = tokio::time::timeout(
            req.timeout,
            self.send_wire("OPTIONS", &req.url, &preflight_headers, &[], req.force_h2c),
        )
        .await
        .map_err(|_| NetError::Timeout)??;

        validate_preflight_response(
            init_origin,
            req.credentials,
            &req.method,
            requested_headers,
            raw.status,
            &raw.headers,
        )?;
        Ok(())
    }

    async fn send_wire(
        &self,
        method: &str,
        url: &ParsedUrl,
        headers: &[(String, String)],
        body: &[u8],
        force_h2c: bool,
    ) -> Result<RawWireResponse, NetError> {
        let tcp = TcpStream::connect(url.socket_addr()).await?;
        let _ = tcp.set_nodelay(true);

        match url.scheme {
            Scheme::Https => {
                let host_clean = url.host.trim_matches(|c| c == '[' || c == ']').to_owned();
                let server_name =
                    ServerName::try_from(host_clean).map_err(|e| NetError::Tls(e.to_string()))?;
                let connector = TlsConnector::from(Arc::clone(&self.tls_config));
                let tls_stream = connector
                    .connect(server_name, tcp)
                    .await
                    .map_err(|e| NetError::Tls(e.to_string()))?;

                let negotiated_h2 = tls_stream
                    .get_ref()
                    .1
                    .alpn_protocol()
                    .is_some_and(|p| p == b"h2");

                if negotiated_h2 {
                    send_h2(tls_stream, method, url, headers, body).await
                } else {
                    send_http11(tls_stream, method, url, headers, body).await
                }
            }
            Scheme::Http => {
                if force_h2c {
                    send_h2(tcp, method, url, headers, body).await
                } else {
                    send_http11(tcp, method, url, headers, body).await
                }
            }
        }
    }

    /// Prefer QUIC on secure, replay-safe requests, retaining the normal policy pipeline.
    pub async fn fetch_http3(&self, req: HttpRequest) -> Result<HttpResponse, NetError> {
        self.fetch_inner(req, true).await
    }
}

struct RawWireResponse {
    status: u16,
    version: HttpVersion,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

async fn send_h2<S>(
    io: S,
    method: &str,
    url: &ParsedUrl,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<RawWireResponse, NetError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut client, h2_conn) = h2::client::handshake(io)
        .await
        .map_err(|e| NetError::Http2Protocol(e.to_string()))?;

    let conn_task = tokio::spawn(async move {
        let _ = h2_conn.await;
    });

    let uri = format!(
        "{}://{}{}",
        url.scheme.as_str(),
        url.host_header(),
        url.path_and_query()
    );
    let mut req_builder = http::Request::builder()
        .method(method)
        .uri(&uri)
        .version(http::Version::HTTP_2);

    for (k, v) in headers {
        if k.eq_ignore_ascii_case("host")
            || k.eq_ignore_ascii_case("connection")
            || k.eq_ignore_ascii_case("transfer-encoding")
        {
            continue;
        }
        req_builder = req_builder.header(k.as_str(), v.as_str());
    }

    let request = req_builder
        .body(())
        .map_err(|e| NetError::Http2Protocol(e.to_string()))?;

    let end_of_stream = body.is_empty();
    let (response_fut, mut send_stream) = client
        .send_request(request, end_of_stream)
        .map_err(|e| NetError::Http2Protocol(e.to_string()))?;

    if !end_of_stream {
        send_stream
            .send_data(Bytes::copy_from_slice(body), true)
            .map_err(|e| NetError::Http2Protocol(e.to_string()))?;
    }

    let response = response_fut
        .await
        .map_err(|e| NetError::Http2Protocol(e.to_string()))?;
    let status = response.status().as_u16();
    let mut resp_headers = Vec::new();
    for (k, v) in response.headers() {
        if let Ok(val) = v.to_str() {
            resp_headers.push((k.as_str().to_owned(), val.to_owned()));
        }
    }

    let mut recv_body = response.into_body();
    let mut out_body = Vec::new();
    while let Some(chunk) = recv_body.data().await {
        let chunk = chunk.map_err(|e| NetError::Http2Protocol(e.to_string()))?;
        out_body.extend_from_slice(&chunk);
        let _ = recv_body.flow_control().release_capacity(chunk.len());
    }
    conn_task.abort();

    Ok(RawWireResponse {
        status,
        version: HttpVersion::Http2,
        headers: resp_headers,
        body: out_body,
    })
}

async fn send_http11<S>(
    mut io: S,
    method: &str,
    url: &ParsedUrl,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<RawWireResponse, NetError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut wire = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
        url.path_and_query(),
        url.host_header()
    );
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("host") || k.eq_ignore_ascii_case("connection") {
            continue;
        }
        wire.push_str(k);
        wire.push_str(": ");
        wire.push_str(v);
        wire.push_str("\r\n");
    }
    if !body.is_empty() && find_header_ci(headers, "content-length").is_none() {
        let _ = write!(wire, "Content-Length: {}\r\n", body.len());
    }
    wire.push_str("\r\n");

    io.write_all(wire.as_bytes()).await?;
    if !body.is_empty() {
        io.write_all(body).await?;
    }
    io.flush().await?;

    let mut raw_buf = Vec::with_capacity(4096);
    io.read_to_end(&mut raw_buf).await?;

    let header_end = find_subslice(&raw_buf, b"\r\n\r\n")
        .ok_or_else(|| NetError::Http1Protocol(String::from("missing CRLFCRLF header end")))?;
    let header_bytes = &raw_buf[..header_end];
    let body_bytes = &raw_buf[header_end + 4..];

    let header_text = String::from_utf8_lossy(header_bytes);
    let mut lines = header_text.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| NetError::Http1Protocol(String::from("missing HTTP status line")))?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| NetError::Http1Protocol(format!("invalid status line: {status_line}")))?;

    let mut resp_headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            resp_headers.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
        }
    }

    let body_out = if method.eq_ignore_ascii_case("HEAD") || status == 204 || status == 304 {
        Vec::new()
    } else if find_header_ci(&resp_headers, "transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        decode_chunked_body(body_bytes)?
    } else if let Some(cl) =
        find_header_ci(&resp_headers, "content-length").and_then(|v| v.trim().parse::<usize>().ok())
    {
        body_bytes[..body_bytes.len().min(cl)].to_vec()
    } else {
        body_bytes.to_vec()
    };

    Ok(RawWireResponse {
        status,
        version: HttpVersion::Http11,
        headers: resp_headers,
        body: body_out,
    })
}

fn decode_chunked_body(input: &[u8]) -> Result<Vec<u8>, NetError> {
    let mut out = Vec::new();
    let mut pos = 0_usize;
    while pos < input.len() {
        let Some(rel_crlf) = find_subslice(&input[pos..], b"\r\n") else {
            return Err(NetError::Http1Protocol(String::from(
                "truncated chunk size line",
            )));
        };
        let size_line = String::from_utf8_lossy(&input[pos..pos + rel_crlf]);
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| NetError::Http1Protocol(format!("invalid chunk size: `{hex_part}`")))?;
        pos += rel_crlf + 2;
        if chunk_len == 0 {
            break;
        }
        if pos + chunk_len > input.len() {
            return Err(NetError::Http1Protocol(String::from(
                "truncated chunk body",
            )));
        }
        out.extend_from_slice(&input[pos..pos + chunk_len]);
        pos += chunk_len;
        if input.get(pos..pos + 2) == Some(b"\r\n") {
            pos += 2;
        }
    }
    Ok(out)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}
