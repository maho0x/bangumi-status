//! The Bangumi Status probe: checks Bangumi from where it runs and reports
//! raw facts to the aggregator, which decides what they mean.

use std::sync::Arc;
use std::time::Duration;

pub mod agg;
pub mod check;
pub mod config;
pub mod legacy;
pub mod update;

/// The release version: `BGS_VERSION` at build time (CI sets it from the
/// tag), else the crate version.
pub const VERSION: &str = match option_env!("BGS_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};
/// The Rust target triple this binary was built for.
pub const TARGET: &str = env!("BGS_TARGET");

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// An HTTP client trusting the bundled Mozilla roots (with post-quantum key
/// exchange), so it works in a `scratch` image with no system certificate
/// store. Checks never follow redirects (an expired session shows up as a
/// 302 to the login page); downloads may (release assets live on a CDN).
pub fn http_client(connect_timeout: Duration, follow_redirects: bool) -> anyhow::Result<reqwest::Client> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().cloned());
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .redirect(if follow_redirects {
            reqwest::redirect::Policy::limited(5)
        } else {
            reqwest::redirect::Policy::none()
        })
        .connect_timeout(connect_timeout)
        .pool_idle_timeout(Duration::from_secs(60))
        .tcp_keepalive(Duration::from_secs(30))
        .build()?)
}
