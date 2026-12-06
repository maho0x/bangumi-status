//! Runs one round of checks and records raw facts. Nothing here decides
//! whether a site is up: the aggregator classifies what probes saw.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bgs_proto::v2::{Credential, ErrorClass, ErrorFacts, HttpFacts, Observation, Plan, PlanTarget, Timing};
use regex::Regex;
use sha2::{Digest, Sha256};

/// Bodies are read up to this size; signatures and captures see no more.
pub const BODY_LIMIT: usize = 256 * 1024;
/// Error messages are cut to this many bytes.
const ERR_LIMIT: usize = 200;

/// The probe's own credentials. Cookies never leave this host.
#[derive(Clone, Debug, Default)]
pub struct Credentials {
    pub cookie: Option<String>,
    /// The env token; a plan's server-managed bearer takes precedence.
    pub api_token: Option<String>,
}

/// A plan compiled for repeated rounds.
pub struct Compiled {
    pub plan: Plan,
    signatures: BTreeMap<String, Vec<String>>,
    captures: BTreeMap<String, Regex>,
}

impl Compiled {
    pub fn new(plan: Plan) -> Self {
        let signatures = plan
            .signatures
            .iter()
            .map(|s| (s.name.clone(), s.all.iter().map(|n| n.to_lowercase()).collect()))
            .collect();
        let captures = plan
            .captures
            .iter()
            .filter_map(|c| match Regex::new(&c.regex) {
                Ok(re) => Some((c.name.clone(), re)),
                Err(err) => {
                    tracing::warn!(capture = c.name, %err, "ignoring capture with an invalid pattern");
                    None
                }
            })
            .collect();
        Self { plan, signatures, captures }
    }
}

pub struct Checker {
    client: reqwest::Client,
    user_agent: String,
    creds: Credentials,
}

impl Checker {
    pub fn new(user_agent: String, creds: Credentials) -> anyhow::Result<Self> {
        let client = crate::http_client(Duration::from_secs(10), false)?;
        Ok(Self { client, user_agent, creds })
    }

    /// The credential a target would be checked with, or `None` when this
    /// probe lacks it (the target is skipped, as in Go).
    pub fn credential_for(&self, c: Credential, plan_bearer: Option<&str>) -> Option<(Credential, Option<String>)> {
        let bearer = plan_bearer.map(str::to_string).or_else(|| self.creds.api_token.clone());
        match c {
            Credential::None => Some((Credential::None, None)),
            Credential::Cookie => self.creds.cookie.clone().map(|v| (Credential::Cookie, Some(v))),
            Credential::Bearer => bearer.map(|v| (Credential::Bearer, Some(v))),
            Credential::BearerOrCookie => bearer
                .map(|v| (Credential::Bearer, Some(v)))
                .or_else(|| self.creds.cookie.clone().map(|v| (Credential::Cookie, Some(v)))),
        }
    }

    /// Checks every target this probe has credentials for, concurrently.
    pub async fn round(self: &Arc<Self>, plan: &Arc<Compiled>, only: impl Fn(&PlanTarget) -> bool) -> Vec<Observation> {
        let mut tasks = tokio::task::JoinSet::new();
        for (i, t) in plan.plan.targets.iter().enumerate() {
            if !only(t) {
                continue;
            }
            let Some(cred) = self.credential_for(t.credential, plan.plan.bearer.as_deref()) else { continue };
            let (me, plan) = (self.clone(), plan.clone());
            tasks.spawn(async move { (i, me.check(&plan, i, cred).await) });
        }
        let mut out: Vec<(usize, Observation)> = tasks.join_all().await;
        out.sort_by_key(|(i, _)| *i);
        out.into_iter().map(|(_, o)| o).collect()
    }

    /// Checks targets one at a time, at least `gap` apart.
    pub async fn sequential(
        &self,
        plan: &Compiled,
        only: impl Fn(&PlanTarget) -> bool,
        gap: Duration,
    ) -> Vec<Observation> {
        let mut out = Vec::new();
        for (i, t) in plan.plan.targets.iter().enumerate() {
            if !only(t) {
                continue;
            }
            let Some(cred) = self.credential_for(t.credential, plan.plan.bearer.as_deref()) else { continue };
            if !out.is_empty() {
                tokio::time::sleep(gap).await;
            }
            out.push(self.check(plan, i, cred).await);
        }
        out
    }

    async fn check(
        &self,
        plan: &Compiled,
        i: usize,
        (credential, secret): (Credential, Option<String>),
    ) -> Observation {
        let t = &plan.plan.targets[i];
        let ts = crate::now();
        let mut o = Observation {
            domain: t.domain.clone(),
            kind: t.kind,
            ts,
            credential,
            cred_fp: secret.as_deref().map(fingerprint),
            ..Observation::default()
        };
        let mut req = self
            .client
            .get(&t.url)
            .timeout(Duration::from_millis(t.timeout_ms.max(1000) as u64))
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT_ENCODING, "identity");
        if t.accept_json {
            req = req.header(reqwest::header::ACCEPT, "application/json");
        }
        match (credential, &secret) {
            (Credential::Cookie, Some(c)) => req = req.header(reqwest::header::COOKIE, c),
            (Credential::Bearer, Some(b)) => req = req.bearer_auth(b),
            _ => {}
        }

        let start = Instant::now();
        let mut resp = match req.send().await {
            Ok(r) => r,
            Err(err) => {
                o.timing.total_ms = elapsed_ms(start);
                o.error = Some(error_facts(&err));
                return o;
            }
        };
        let ttfb = elapsed_ms(start);
        let code = resp.status().as_u16();
        let location = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()).map(str::to_string);
        let mut body = Vec::new();
        let mut read_err = None;
        if (200..300).contains(&code) {
            loop {
                match resp.chunk().await {
                    Ok(Some(chunk)) => {
                        let room = BODY_LIMIT - body.len();
                        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
                        if body.len() >= BODY_LIMIT {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        read_err = Some(err);
                        break;
                    }
                }
            }
        }
        o.timing = Timing { ttfb_ms: Some(ttfb), total_ms: elapsed_ms(start) };
        o.http = Some(HttpFacts { code, location, body_len: body.len() as u32 });
        if let Some(err) = read_err {
            o.error = Some(ErrorFacts { class: ErrorClass::Body, msg: trim(&chain(&err)) });
            return o;
        }
        if !body.is_empty() {
            let text = String::from_utf8_lossy(&body);
            let lower = text.to_lowercase();
            o.matched = t
                .signatures
                .iter()
                .filter(|name| {
                    plan.signatures
                        .get(*name)
                        .is_some_and(|all| !all.is_empty() && all.iter().all(|n| lower.contains(n)))
                })
                .cloned()
                .collect();
            for name in &t.captures {
                if let Some(v) = plan.captures.get(name).and_then(|re| re.captures(&text)).and_then(|c| c.get(1)) {
                    o.captures.insert(name.clone(), v.as_str().to_string());
                }
            }
        }
        o
    }
}

/// First 8 bytes of SHA-256, hex: tells a replaced credential from a
/// still-broken one without revealing either.
pub fn fingerprint(secret: &str) -> String {
    hex::encode(&Sha256::digest(secret.as_bytes())[..8])
}

fn elapsed_ms(start: Instant) -> u32 {
    start.elapsed().as_millis().min(u32::MAX as u128) as u32
}

/// Maps a transport error to a class by walking its source chain.
pub fn error_facts(err: &reqwest::Error) -> ErrorFacts {
    let msg = chain(err);
    let lower = msg.to_lowercase();
    let io_kind = std::iter::successors(Some(err as &dyn std::error::Error), |e| e.source())
        .find_map(|e| e.downcast_ref::<std::io::Error>().map(std::io::Error::kind));
    let tls = std::iter::successors(Some(err as &dyn std::error::Error), |e| e.source())
        .any(|e| e.downcast_ref::<rustls::Error>().is_some());
    use std::io::ErrorKind::*;
    let class = if err.is_timeout() || lower.contains("timed out") {
        ErrorClass::Timeout
    } else if lower.contains("dns error") || lower.contains("failed to lookup address") {
        ErrorClass::Dns
    } else if tls || lower.contains("certificate") || lower.contains("handshake") || lower.contains("tls") {
        ErrorClass::Tls
    } else if matches!(io_kind, Some(ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof))
        || lower.contains("connection reset")
        || lower.contains("connection closed")
    {
        ErrorClass::Reset
    } else if err.is_connect() {
        ErrorClass::Connect
    } else if lower.contains("http2") || lower.contains("h2 protocol") || lower.contains("stream error") {
        ErrorClass::Http2
    } else {
        ErrorClass::Other
    };
    ErrorFacts { class, msg: trim(&msg) }
}

/// The error and its sources, `: `-joined, without repeats.
fn chain(err: &dyn std::error::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = Some(err);
    while let Some(e) = cur {
        let s = e.to_string();
        if !parts.iter().any(|p| p.contains(&s)) {
            parts.push(s);
        }
        cur = e.source();
    }
    parts.join(": ")
}

fn trim(s: &str) -> String {
    if s.len() <= ERR_LIMIT {
        return s.to_string();
    }
    let mut end = ERR_LIMIT;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_are_short_and_stable() {
        assert_eq!(fingerprint("token"), fingerprint("token"));
        assert_eq!(fingerprint("token").len(), 16);
        assert_ne!(fingerprint("token"), fingerprint("token2"));
    }

    #[test]
    fn trims_on_char_boundaries() {
        let s = "错".repeat(100);
        assert!(trim(&s).len() <= ERR_LIMIT);
        assert!(trim("short") == "short");
    }

    #[test]
    fn credential_selection() {
        let c = Checker::new("ua".into(), Credentials { cookie: Some("c".into()), api_token: None }).unwrap();
        assert_eq!(c.credential_for(Credential::Bearer, None), None);
        assert_eq!(c.credential_for(Credential::BearerOrCookie, None), Some((Credential::Cookie, Some("c".into()))));
        assert_eq!(
            c.credential_for(Credential::BearerOrCookie, Some("srv")),
            Some((Credential::Bearer, Some("srv".into())))
        );
        assert_eq!(c.credential_for(Credential::None, None), Some((Credential::None, None)));
    }
}
