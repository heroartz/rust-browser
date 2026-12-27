use super::{HttpClient, HttpVersion, NetError, ParsedUrl, RawWireResponse};
use bytes::Buf;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Alternatives(Mutex<HashMap<String, (u16, Instant)>>);

impl Alternatives {
    fn observe(&self, origin: &str, header: &str) {
        let Ok(mut map) = self.0.lock() else {
            return;
        };
        let now = Instant::now();
        map.retain(|_, (_, deadline)| *deadline > now);
        if header.trim() == "clear" {
            map.remove(origin);
            return;
        }
        for item in header.split(',') {
            let mut parts = item.split(';').map(str::trim);
            // Only accept same-host alternatives. Never change SNI or :authority.
            let Some(port) = parts
                .next()
                .and_then(|s| s.strip_prefix(r#"h3=":"#))
                .and_then(|s| s.strip_suffix('"'))
                .and_then(|s| s.parse::<u16>().ok())
                .filter(|p| *p != 0)
            else {
                continue;
            };
            let age = parts
                .find_map(|s| s.strip_prefix("ma="))
                .map_or(86400, |s| s.parse::<u64>().unwrap_or(0).min(86400));
            if age == 0 {
                map.remove(origin);
            } else if map.len() < 1024 || map.contains_key(origin) {
                map.insert(origin.to_owned(), (port, now + Duration::from_secs(age)));
            }
            break;
        }
    }
    fn port(&self, origin: &str) -> Option<u16> {
        self.0
            .lock()
            .ok()?
            .get(origin)
            .filter(|(_, end)| *end > Instant::now())
            .map(|v| v.0)
    }
}

impl HttpClient {
    pub(super) async fn negotiated_wire(
        &self,
        prefer: bool,
        timeout: Duration,
        method: &str,
        url: &ParsedUrl,
        headers: &[(String, String)],
        body: &[u8],
        h2c: bool,
    ) -> Result<RawWireResponse, NetError> {
        if !url.scheme.is_secure() {
            return self.send_wire(method, url, headers, body, h2c).await;
        }
        let origin = url.origin().serialize();
        let mut response = None;
        if matches!(method, "GET" | "HEAD")
            && body.is_empty()
            && let Some(port) = self
                .alternatives
                .port(&origin)
                .or(prefer.then_some(url.port))
        {
            response = tokio::time::timeout(
                (timeout / 2).min(Duration::from_secs(3)),
                self.quic_request(port, method, url, headers),
            )
            .await
            .ok()
            .and_then(Result::ok);
            if response.is_none() {
                self.alternatives.observe(&origin, "clear");
            }
        }
        let raw = match response {
            Some(r) => r,
            None => self.send_wire(method, url, headers, body, h2c).await?,
        };
        for (key, value) in &raw.headers {
            if key.eq_ignore_ascii_case("alt-svc") {
                self.alternatives.observe(&origin, value);
            }
        }
        Ok(raw)
    }

    async fn quic_request(
        &self,
        port: u16,
        method: &str,
        url: &ParsedUrl,
        headers: &[(String, String)],
    ) -> Result<RawWireResponse, Box<dyn std::error::Error + Send + Sync>> {
        let host = url.host.trim_matches(['[', ']']);
        let remote = tokio::net::lookup_host((host, port))
            .await?
            .next()
            .ok_or("no address")?;
        let mut tls = (*self.tls_config).clone();
        tls.alpn_protocols = vec![b"h3".to_vec()];
        let config = quinn::crypto::rustls::QuicClientConfig::try_from(tls)?;
        let mut endpoint = quinn::Endpoint::client(
            if remote.is_ipv4() {
                "0.0.0.0:0"
            } else {
                "[::]:0"
            }
            .parse()?,
        )?;
        endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(config)));
        let connection = endpoint.connect(remote, host)?.await?;
        let (mut driver, mut sender) =
            h3::client::new(h3_quinn::Connection::new(connection)).await?;
        let request = async {
            let mut builder = http::Request::builder()
                .uri(url.without_fragment())
                .method(method)
                .version(http::Version::HTTP_3);
            for (name, value) in headers {
                if !matches!(
                    name.to_ascii_lowercase().as_str(),
                    "host"
                        | "connection"
                        | "transfer-encoding"
                        | "upgrade"
                        | "keep-alive"
                        | "proxy-connection"
                ) {
                    builder = builder.header(name, value);
                }
            }
            let mut stream = sender.send_request(builder.body(())?).await?;
            stream.finish().await?;
            let response = stream.recv_response().await?;
            let mut body = Vec::new();
            while let Some(mut chunk) = stream.recv_data().await? {
                let len = chunk.remaining();
                body.extend_from_slice(&chunk.copy_to_bytes(len));
            }
            Ok(RawWireResponse {
                version: HttpVersion::Http3,
                status: response.status().as_u16(),
                headers: response
                    .headers()
                    .iter()
                    .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_owned())))
                    .collect(),
                body,
            })
        };
        tokio::select! {r=request=>r,err=std::future::poll_fn(|cx|driver.poll_close(cx))=>Err(Box::new(err) as _)}
    }
}

#[test]
fn alt_svc_scoped_expiry_and_clear() {
    let cache = Alternatives::default();
    cache.observe("a", r#"h2=":443", h3=":8443"; ma=60"#);
    assert_eq!(cache.port("a"), Some(8443));
    assert_eq!(cache.port("b"), None);
    cache.observe("a", r#"h3=":443"; ma=0"#);
    assert_eq!(cache.port("a"), None);
    cache.observe("a", r#"h3="other:443""#);
    assert_eq!(cache.port("a"), None);
    cache.observe("a", r#"h3=":443""#);
    cache.observe("a", "clear");
    assert_eq!(cache.port("a"), None);
}
