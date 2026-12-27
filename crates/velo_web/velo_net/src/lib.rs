//! `velo-net` — Pure-Rust Velo-Web networking stack.
//!
//! Phase 1 implemented modules:
//! - `url`: RFC 3986 / WHATWG URL parser, `Origin`, relative resolution
//! - `tls`: `rustls` TLS 1.2/1.3 + Windows native root store + `webpki-roots` + ALPN
//! - `encoding`: `gzip`, `deflate`, `br` (Brotli) decoding
//! - `cookie`: RFC 6265bis Cookie Jar (Domain, Path, Expires, Max-Age, Secure, HttpOnly, SameSite, Partitioned, SQLite WAL)
//! - `cors`: Fetch CORS + Preflight `OPTIONS` + `Sec-Fetch-*`
//! - `cache`: Bounded LRU HTTP RAM cache (`Cache-Control`, `ETag`/`304`, `Vary`, `206` range segments)
//! - `client`: Async HTTP/1.1 + HTTP/2 (`h2`) client with redirects, `Range`/`206`, and Adblock hook

pub mod cache;
pub mod client;
pub mod cookie;
pub mod cors;
pub mod encoding;
pub mod sse;
pub mod tls;
pub mod url;
pub mod ws;

pub use cache::{CacheLookup, CachedResponse, HttpCache};
pub use client::{
    ByteRange, ContentRange, HttpClient, HttpRequest, HttpResponse, HttpVersion, NetError,
};
pub use cookie::{CookieContext, CookieJar, SameSite, StoredCookie};
pub use cors::{CorsError, CredentialsMode, RequestMode};
pub use sse::{SseClient, SseError, SseEvent, SseParser};
pub use url::{Origin, ParsedUrl, Scheme, UrlError};
pub use ws::{WebSocketClient, WsError, WsMessage};

/// Connects an RFC 6455 WebSocket client (`ws://` or `wss://`).
pub async fn connect_websocket(url: &str) -> Result<WebSocketClient, WsError> {
    WebSocketClient::connect(url).await
}

/// Connects a streaming Server-Sent Events (`text/event-stream`) client with optional `Last-Event-ID`.
pub async fn connect_event_source(
    url: &str,
    last_event_id: Option<&str>,
) -> Result<SseClient, SseError> {
    SseClient::connect(url, last_event_id, &[], &[]).await
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;
    use velo_adblock::AdblockEngine;

    #[test]
    fn url_parses_and_resolves_relative_paths_and_origins() {
        let base = ParsedUrl::parse("https://Example.COM:443/a/b/index.html?x=1#top").expect("url");
        assert_eq!(base.host, "example.com");
        assert_eq!(base.origin().serialize(), "https://example.com");
        let rel = base.resolve("../c/page.html?q=2").expect("resolve");
        assert_eq!(rel.to_string(), "https://example.com/a/c/page.html?q=2");
        let scheme_rel = base
            .resolve("//cdn.example.com/app.js")
            .expect("scheme rel");
        assert_eq!(scheme_rel.to_string(), "https://cdn.example.com/app.js");
        assert!(base.origin().is_same_site(&scheme_rel.origin()));
    }

    #[test]
    fn cookie_jar_enforces_domain_path_secure_httponly_samesite_and_expiry() {
        let jar = CookieJar::in_memory();
        let https_url = ParsedUrl::parse("https://app.example.com/account/profile").expect("url");
        let http_url = ParsedUrl::parse("http://app.example.com/account/profile").expect("url");
        let now = 1_700_000_000_i64;

        jar.store_set_cookie_at(
            &https_url,
            "sid=abc123; Domain=.example.com; Path=/account; Secure; HttpOnly; SameSite=Strict; Max-Age=3600",
            now,
        );
        jar.store_set_cookie_at(&https_url, "theme=dark; Path=/; SameSite=Lax", now);
        // Must reject cookie for unrelated domain
        jar.store_set_cookie_at(&https_url, "evil=1; Domain=other.com", now);
        // Must reject SameSite=None without Secure
        jar.store_set_cookie_at(&https_url, "bad=1; SameSite=None", now);

        // HTTPS same-site navigation gets both
        let hdr = jar
            .cookie_header_for_at(&https_url, CookieContext::http_navigation(true), now + 10)
            .expect("cookies");
        assert!(hdr.contains("sid=abc123"));
        assert!(hdr.contains("theme=dark"));
        assert!(!hdr.contains("evil=1"));

        // document.cookie omits HttpOnly
        let doc_hdr = jar
            .cookie_header_for_at(&https_url, CookieContext::document_cookie(), now + 10)
            .expect("doc cookie");
        assert!(!doc_hdr.contains("sid=abc123"));
        assert!(doc_hdr.contains("theme=dark"));

        // HTTP omits Secure cookie
        let http_hdr = jar
            .cookie_header_for_at(&http_url, CookieContext::http_navigation(true), now + 10)
            .expect("http cookie");
        assert!(!http_hdr.contains("sid=abc123"));
        assert!(http_hdr.contains("theme=dark"));

        // Cross-site subresource omits Strict & Lax cookies
        assert!(
            jar.cookie_header_for_at(&https_url, CookieContext::subresource(false), now + 10)
                .is_none()
        );

        // Expired after Max-Age
        let after = jar
            .cookie_header_for_at(&https_url, CookieContext::http_navigation(true), now + 4000)
            .expect("theme persists");
        assert!(!after.contains("sid=abc123"));
    }

    #[tokio::test]
    async fn http11_supports_gzip_brotli_chunked_redirects_range_cookies_cors_and_cache() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");

        let server = tokio::spawn(async move {
            for _ in 0..16 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0_u8; 4096];
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    let req_txt = String::from_utf8_lossy(&buf[..n]);
                    let first = req_txt.lines().next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("GET");
                    let path = parts.next().unwrap_or("/");

                    let resp: Vec<u8> = match (method, path) {
                        ("GET", "/gzip") => {
                            let mut enc = GzEncoder::new(Vec::new(), Compression::default());
                            enc.write_all(b"hello gzip velo-net").expect("gz write");
                            let gz = enc.finish().expect("gz finish");
                            let mut r = format!(
                                "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
                                gz.len()
                            )
                            .into_bytes();
                            r.extend_from_slice(&gz);
                            r
                        }
                        ("GET", "/br") => {
                            let mut br_out = Vec::new();
                            {
                                let mut w = brotli::CompressorWriter::new(&mut br_out, 4096, 4, 22);
                                w.write_all(b"hello brotli velo-net").expect("br write");
                            }
                            let mut r = format!(
                                "HTTP/1.1 200 OK\r\nContent-Encoding: br\r\nContent-Length: {}\r\n\r\n",
                                br_out.len()
                            )
                            .into_bytes();
                            r.extend_from_slice(&br_out);
                            r
                        }
                        ("GET", "/redirect") => b"HTTP/1.1 302 Found\r\nLocation: /final\r\nSet-Cookie: hop=ok; Path=/\r\nContent-Length: 0\r\n\r\n".to_vec(),
                        ("GET", "/final") => {
                            let has_cookie = req_txt.to_ascii_lowercase().contains("cookie: hop=ok");
                            let body = if has_cookie { "cookie-ok" } else { "cookie-missing" };
                            format!(
                                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
                                body.len()
                            )
                            .into_bytes()
                        }
                        ("GET", "/range") => {
                            let full = b"0123456789ABCDEF";
                            if req_txt.to_ascii_lowercase().contains("range: bytes=4-9") {
                                let slice = &full[4..=9];
                                format!(
                                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4-9/16\r\nContent-Length: {}\r\n\r\n{}",
                                    slice.len(),
                                    String::from_utf8_lossy(slice)
                                )
                                .into_bytes()
                            } else {
                                b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\n0123456789ABCDEF".to_vec()
                            }
                        }
                        ("OPTIONS", "/cors-api") => {
                            b"HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: https://app.test\r\nAccess-Control-Allow-Methods: PUT, GET\r\nAccess-Control-Allow-Headers: x-velo-token\r\nAccess-Control-Allow-Credentials: true\r\n\r\n".to_vec()
                        }
                        ("PUT", "/cors-api") => {
                            b"HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: https://app.test\r\nAccess-Control-Allow-Credentials: true\r\nContent-Length: 7\r\n\r\ncors-ok".to_vec()
                        }
                        ("GET", "/cached") => {
                            if req_txt.to_ascii_lowercase().contains("if-none-match: \"v1\"") {
                                b"HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nCache-Control: max-age=60\r\n\r\n".to_vec()
                            } else {
                                b"HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nCache-Control: no-cache\r\nContent-Length: 9\r\n\r\ncached-v1".to_vec()
                            }
                        }
                        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
                    };
                    let _ = sock.write_all(&resp).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let client = HttpClient::new();
        let base = format!("http://{addr}");

        // 1. Gzip
        let r_gz = client
            .fetch(HttpRequest::get(&format!("{base}/gzip")).expect("req"))
            .await
            .expect("gzip fetch");
        assert_eq!(r_gz.body, b"hello gzip velo-net");

        // 2. Brotli
        let r_br = client
            .fetch(HttpRequest::get(&format!("{base}/br")).expect("req"))
            .await
            .expect("br fetch");
        assert_eq!(r_br.body, b"hello brotli velo-net");

        // 3. Redirect + Set-Cookie + Chunked Transfer-Encoding
        let r_red = client
            .fetch(HttpRequest::get(&format!("{base}/redirect")).expect("req"))
            .await
            .expect("redirect fetch");
        assert_eq!(r_red.redirect_count, 1);
        assert_eq!(r_red.body, b"cookie-ok");

        // 4. Range / 206 Partial Content
        let mut range_req = HttpRequest::get(&format!("{base}/range")).expect("req");
        range_req.range = Some(ByteRange {
            start: 4,
            end: Some(9),
        });
        let r_rng = client.fetch(range_req).await.expect("range fetch");
        assert_eq!(r_rng.status, 206);
        assert_eq!(r_rng.body, b"456789");
        assert_eq!(
            r_rng.content_range,
            Some(ContentRange {
                start: 4,
                end: 9,
                total: Some(16),
            })
        );

        // 5. CORS Preflight + Credentials
        let mut cors_req = HttpRequest::get(&format!("{base}/cors-api")).expect("req");
        cors_req.method = String::from("PUT");
        cors_req.mode = RequestMode::Cors;
        cors_req.credentials = CredentialsMode::Include;
        cors_req.initiator_origin = Some(ParsedUrl::parse("https://app.test").expect("o").origin());
        cors_req
            .headers
            .push((String::from("x-velo-token"), String::from("secret")));
        let r_cors = client.fetch(cors_req).await.expect("cors fetch");
        assert_eq!(r_cors.body, b"cors-ok");

        // 6. ETag / 304 Cache revalidation + fresh hit
        let c1 = client
            .fetch(HttpRequest::get(&format!("{base}/cached")).expect("req"))
            .await
            .expect("c1");
        assert!(!c1.from_cache);
        assert_eq!(c1.body, b"cached-v1");
        let c2 = client
            .fetch(HttpRequest::get(&format!("{base}/cached")).expect("req"))
            .await
            .expect("c2");
        assert!(c2.from_cache);
        assert_eq!(c2.body, b"cached-v1");

        // 7. Adblock hook cancels ad subresource URL before hitting network
        let adblock = Arc::new(AdblockEngine::initialize(true, None, Vec::new()));
        let shielded = HttpClient::new().with_adblock(adblock);
        let mut ad_req =
            HttpRequest::get("https://doubleclick.net/pagead/js/adsbygoogle.js").expect("r");
        ad_req.resource_type = String::from("script");
        ad_req.initiator_origin =
            Some(ParsedUrl::parse("https://example.com").expect("o").origin());
        let blocked_res = shielded.fetch(ad_req).await;
        assert!(matches!(blocked_res, Err(NetError::BlockedByAdblock(_))));

        server.abort();
    }

    #[tokio::test]
    async fn tls13_and_http2_alpn_multiplexed_request_succeeds() {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cert = rcgen::generate_simple_self_signed(vec![String::from("localhost")])
            .expect("generate self-signed cert");
        let cert_der = cert.cert.der().clone();
        let key_der = rustls::pki_types::PrivateKeyDer::try_from(cert.key_pair.serialize_der())
            .expect("private key");

        let mut server_cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("tls versions")
            .with_no_client_auth()
            .with_single_cert(vec![cert_der.clone()], key_der)
            .expect("server tls config");
        server_cfg.alpn_protocols = vec![b"h2".to_vec()];
        let acceptor = TlsAcceptor::from(Arc::new(server_cfg));

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();

        let srv = tokio::spawn(async move {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let Ok(tls) = acceptor.accept(tcp).await else {
                return;
            };
            let Ok(mut conn) = h2::server::handshake(tls).await else {
                return;
            };
            if let Some(Ok((_req, mut respond))) = conn.accept().await {
                let resp = http::Response::builder()
                    .status(200)
                    .header("content-type", "text/plain")
                    .body(())
                    .expect("h2 resp");
                if let Ok(mut send) = respond.send_response(resp, false) {
                    let _ = send.send_data(Bytes::from_static(b"hello-http2-tls13"), true);
                }
            }
            let _ = conn.accept().await;
        });

        let client = HttpClient::new().with_extra_root_certs(&[cert_der]);
        let req = HttpRequest::get(&format!("https://localhost:{port}/h2test")).expect("req");
        let resp = client.fetch_http3(req).await.expect("fallback to h2 tls");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.version, HttpVersion::Http2);
        assert_eq!(resp.body, b"hello-http2-tls13");

        srv.abort();
    }

    #[tokio::test]
    async fn quic_h3_round_trip() {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cert = rcgen::generate_simple_self_signed(vec![String::from("127.0.0.1")])
            .expect("certificate");
        let der = cert.cert.der().clone();
        let key =
            rustls::pki_types::PrivateKeyDer::try_from(cert.key_pair.serialize_der()).expect("key");
        let mut tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("TLS")
            .with_no_client_auth()
            .with_single_cert(vec![der.clone()], key)
            .expect("server");
        tls.alpn_protocols = vec![b"h3".to_vec()];
        let config = quinn::crypto::rustls::QuicServerConfig::try_from(tls).expect("quic config");
        let server = quinn::Endpoint::server(
            quinn::ServerConfig::with_crypto(Arc::new(config)),
            "127.0.0.1:0".parse().expect("address"),
        )
        .expect("bind");
        let addr = server.local_addr().expect("udp");
        let task = tokio::spawn(async move {
            let c = server
                .accept()
                .await
                .expect("incoming")
                .await
                .expect("handshake");
            let mut h3 = h3::server::Connection::<_, Bytes>::new(h3_quinn::Connection::new(c))
                .await
                .expect("h3");
            let resolver = h3.accept().await.expect("accept").expect("request");
            let (request, mut stream) = resolver.resolve_request().await.expect("headers");
            assert_eq!(request.uri().path(), "/test");
            stream
                .send_response(http::Response::new(()))
                .await
                .expect("send headers");
            stream
                .send_data(Bytes::from_static(b"quic"))
                .await
                .expect("body");
            stream.finish().await.expect("fin");
            let _ = h3.accept().await;
        });
        let client = HttpClient::new().with_extra_root_certs(&[der]);
        let req = HttpRequest::get(&format!("https://{addr}/test")).expect("url");
        let response = client.fetch_http3(req).await.expect("http/3");
        assert_eq!(response.version, HttpVersion::Http3);
        assert_eq!(response.body, b"quic");
        task.abort();
    }

    #[tokio::test]
    async fn websocket_rfc6455_handles_text_binary_fragmentation_ping_pong_and_close() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
        let addr = listener.local_addr().expect("addr");

        let srv = tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let _ = ws::accept_plain_handshake(&mut sock).await.expect("hs");

            // 1. Echo text frame back as 2 fragmented frames with an interleaved Ping!
            let (fin1, op1, p1) = ws::read_single_frame(&mut sock).await.expect("f1");
            assert!(fin1 && op1 == 0x1);
            let txt = String::from_utf8(p1).expect("utf8");
            let half = txt.len() / 2;
            let f_start = ws::encode_server_frame(false, 0x1, &txt.as_bytes()[..half]);
            let f_ping = ws::encode_server_frame(true, 0x9, b"hb");
            let f_end = ws::encode_server_frame(true, 0x0, &txt.as_bytes()[half..]);
            sock.write_all(&f_start).await.expect("w1");
            sock.write_all(&f_ping).await.expect("wping");
            sock.write_all(&f_end).await.expect("w2");
            sock.flush().await.expect("fl");

            // Client must auto-reply Pong to our interleaved Ping
            let (_, pop, ppay) = ws::read_single_frame(&mut sock).await.expect("pong");
            assert_eq!(pop, 0xA);
            assert_eq!(ppay, b"hb");

            // 2. Echo binary frame back
            let (fin2, op2, p2) = ws::read_single_frame(&mut sock).await.expect("f2");
            assert!(fin2 && op2 == 0x2);
            let bin_resp = ws::encode_server_frame(true, 0x2, &p2);
            sock.write_all(&bin_resp).await.expect("wbin");
            sock.flush().await.expect("fl2");

            // 3. Receive Close frame & echo Close
            let (_, cop, cpay) = ws::read_single_frame(&mut sock).await.expect("close");
            assert_eq!(cop, 0x8);
            let close_resp = ws::encode_server_frame(true, 0x8, &cpay);
            let _ = sock.write_all(&close_resp).await;
        });

        let mut client = connect_websocket(&format!("ws://{addr}/chat"))
            .await
            .expect("connect ws");
        client.send_text("hello-velo-ws").await.expect("send text");
        assert_eq!(
            client.recv().await.expect("recv text"),
            WsMessage::Text(String::from("hello-velo-ws"))
        );

        client
            .send_binary(&[0xDE, 0xAD, 0xBE, 0xEF])
            .await
            .expect("send bin");
        assert_eq!(
            client.recv().await.expect("recv bin"),
            WsMessage::Binary(vec![0xDE, 0xAD, 0xBE, 0xEF])
        );

        client.send_close(Some(1000), "bye").await.expect("close");
        assert_eq!(
            client.recv().await.expect("recv close"),
            WsMessage::Close(Some((1000, String::from("bye"))))
        );
        let _ = srv.await;
    }

    #[tokio::test]
    async fn sse_client_parses_events_and_sends_last_event_id() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind sse");
        let addr = listener.local_addr().expect("addr");

        let srv = tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut req_buf = [0_u8; 2048];
            let n = sock.read(&mut req_buf).await.expect("read req");
            let req = String::from_utf8_lossy(&req_buf[..n]);
            assert!(
                req.to_ascii_lowercase().contains("last-event-id: evt-41"),
                "missing Last-Event-ID header: {req}"
            );

            let body = ": keepalive\nretry: 2500\nid: evt-42\nevent: update\ndata: line1\ndata: line2\n\ndata: plain\n\n";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.expect("write sse");
            let _ = sock.shutdown().await;
        });

        let mut sse = connect_event_source(&format!("http://{addr}/events"), Some("evt-41"))
            .await
            .expect("connect sse");

        let e1 = sse.next_event().await.expect("e1").expect("some e1");
        assert_eq!(e1.event_type, "update");
        assert_eq!(e1.data, "line1\nline2");
        assert_eq!(e1.id, "evt-42");
        assert_eq!(e1.retry_ms, Some(2500));

        let e2 = sse.next_event().await.expect("e2").expect("some e2");
        assert_eq!(e2.event_type, "message");
        assert_eq!(e2.data, "plain");
        assert_eq!(e2.id, "evt-42");

        assert_eq!(sse.next_event().await.expect("eof"), None);
        assert_eq!(sse.last_event_id(), "evt-42");
        let _ = srv.await;
    }

    #[tokio::test]
    async fn zstd_content_encoding_decodes_over_http_and_rejects_corrupt_frames() {
        let original =
            b"Velo Browser zstd HTTP payload verification: 0123456789 repeated!".repeat(16);
        let compressed = zstd::stream::encode_all(original.as_slice(), 3).expect("zstd encode");

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind zstd");
        let addr = listener.local_addr().expect("addr");
        let compressed_srv = compressed.clone();

        let srv = tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut req_buf = [0_u8; 2048];
            let n = sock.read(&mut req_buf).await.expect("read req");
            let req = String::from_utf8_lossy(&req_buf[..n]);
            assert!(
                req.to_ascii_lowercase().contains("zstd"),
                "client should advertise zstd in Accept-Encoding: {req}"
            );
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Encoding: zstd\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                compressed_srv.len()
            );
            sock.write_all(head.as_bytes()).await.expect("head");
            sock.write_all(&compressed_srv).await.expect("body");
            let _ = sock.shutdown().await;
        });

        let client = HttpClient::new();
        let req = HttpRequest::get(&format!("http://{addr}/zstd")).expect("req");
        let resp = client.fetch(req).await.expect("fetch zstd");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, original);
        let _ = srv.await;

        // Corrupt zstd frame must return an error cleanly (never panic)
        assert!(encoding::decode_body(b"not-a-valid-zstd-frame", Some("zstd")).is_err());
    }
}
