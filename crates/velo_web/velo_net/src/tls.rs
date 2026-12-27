//! TLS 1.2/1.3 client configuration via `rustls` (`ring` provider) + Windows native root
//! certificate store + `webpki-roots` fallback + ALPN (`h2`, `http/1.1`).

use rustls::pki_types::CertificateDer;
use rustls::{ClientConfig, RootCertStore};
use std::sync::Arc;
use tracing::debug;

#[allow(deprecated)]
fn ring_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Builds a `rustls::ClientConfig` supporting TLS 1.2/1.3, ALPN (`h2`, `http/1.1`),
/// Windows native root certificates, `webpki-roots`, and optional extra test CA certs.
#[must_use]
pub fn build_tls_client_config(
    extra_roots: &[CertificateDer<'static>],
    alpn_protocols: &[&[u8]],
) -> Arc<ClientConfig> {
    let provider = ring_provider();

    let mut root_store = RootCertStore::empty();

    // 1. Load Windows native OS trusted root store.
    let native = rustls_native_certs::load_native_certs();
    let mut loaded_native = 0_usize;
    for cert in native.certs {
        if root_store.add(cert).is_ok() {
            loaded_native += 1;
        }
    }
    debug!(loaded_native, "Loaded native OS TLS root certificates");

    // 2. Always include Mozilla WebPKI roots as baseline guarantee.
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

    // 3. Extra custom CA roots (e.g. local TLS/HTTP2 conformance test servers).
    for cert in extra_roots {
        let _ = root_store.add(cert.clone());
    }

    let mut config =
        match ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions() {
            Ok(b) => b.with_root_certificates(root_store).with_no_client_auth(),
            Err(_) =>
            {
                #[allow(deprecated)]
                ClientConfig::builder()
                    .with_root_certificates(root_store)
                    .with_no_client_auth()
            }
        };
    config.alpn_protocols = alpn_protocols.iter().map(|p| (*p).to_vec()).collect();
    Arc::new(config)
}
