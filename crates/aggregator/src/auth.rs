//! Probe authentication for ingest, reports and plans.
//!
//! Three kinds of token are accepted:
//! - the legacy shared `INGEST_SECRET`, which may report as any probe id;
//! - legacy third-party `INGEST_SECRETS`, each bound to a probe-id prefix;
//! - per-probe tokens issued by the console, stored as SHA-256 hashes and
//!   bound to exactly one probe id.

use sha2::{Digest, Sha256};

use crate::store::Store;

/// What a token may do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Grant {
    /// The legacy shared secret: any probe id.
    Any,
    /// A legacy third-party token: ids strictly inside the prefix.
    Prefix(String),
    /// A console-issued token: exactly this probe.
    Probe(String),
}

impl Grant {
    pub fn allows(&self, probe: &str) -> bool {
        match self {
            Grant::Any => !probe.is_empty(),
            Grant::Prefix(p) => probe.starts_with(p.as_str()) && probe.len() > p.len(),
            Grant::Probe(p) => p == probe,
        }
    }

    /// Probes reporting with a legacy token vote immediately, as they always
    /// have; console-issued probes start on probation.
    pub fn is_legacy(&self) -> bool {
        !matches!(self, Grant::Probe(_))
    }
}

pub struct IngestAuth {
    shared: Option<String>,
    prefixes: Vec<(String, String)>,
    store: Store,
}

impl IngestAuth {
    pub fn new(shared: Option<String>, prefixes: Vec<(String, String)>, store: Store) -> Self {
        Self { shared, prefixes, store }
    }

    /// The grant behind a bearer token, if the token is known.
    pub async fn grant(&self, token: &str) -> anyhow::Result<Option<Grant>> {
        if token.is_empty() {
            return Ok(None);
        }
        if self.shared.as_deref().is_some_and(|s| ct_eq(s, token)) {
            return Ok(Some(Grant::Any));
        }
        if let Some((_, prefix)) = self.prefixes.iter().find(|(t, _)| ct_eq(t, token)) {
            return Ok(Some(Grant::Prefix(prefix.clone())));
        }
        Ok(self.store.probe_for_token(&hash_token(token)).await?.map(Grant::Probe))
    }
}

/// Hex SHA-256 of a token: what the database stores. Tokens are 256-bit
/// random, so a plain hash is enough.
pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// Constant-time for equal lengths.
fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The bearer token in an `Authorization` header.
pub fn bearer(headers: &axum::http::HeaderMap) -> Option<&str> {
    headers.get(axum::http::header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ").map(str::trim)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grants() {
        assert!(Grant::Any.allows("x"));
        assert!(!Grant::Any.allows(""));
        let p = Grant::Prefix("alice-".into());
        assert!(p.allows("alice-tokyo"));
        assert!(!p.allows("alice-"));
        assert!(!p.allows("bob-tokyo"));
        assert!(Grant::Probe("a".into()).allows("a"));
        assert!(!Grant::Probe("a".into()).allows("ab"));
        assert!(ct_eq("abc", "abc") && !ct_eq("abc", "abd") && !ct_eq("abc", "ab"));
    }
}
