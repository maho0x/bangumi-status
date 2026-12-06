//! Classification: what one probe observation says about a component.
//!
//! Classes, not statuses, are what the engine votes on, because different
//! failures deserve different treatment: a timeout may be the probe's own
//! network path, a Chobits error page is the origin itself speaking, and a 401
//! on a signed-in check usually means the probe's credential expired.

use bgs_proto::v2::{self, ErrorClass};
use bgs_proto::{Kind, Status, v1};
use serde::{Deserialize, Serialize};

use crate::target::{Catalog, Target};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    /// A healthy response.
    Ok,
    /// HTTP 5xx.
    Server,
    /// A 2xx body carrying a known error page.
    Signature,
    /// DNS, connect, TLS, timeout, reset, HTTP/2 or body-read failure.
    Network,
    /// A non-credential 4xx, including 429.
    Client,
    /// The credential was refused: 401/403, a bounce to the login page, or a
    /// signed-in page without the signed-in marker.
    Credential,
    /// Says nothing either way.
    Abstain,
}

impl Class {
    /// Failures that count toward `down`.
    pub fn is_down(self) -> bool {
        matches!(self, Class::Server | Class::Signature | Class::Network)
    }

    pub fn is_bad(self) -> bool {
        self.is_down() || matches!(self, Class::Client | Class::Credential)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Class::Ok => "ok",
            Class::Server => "server",
            Class::Signature => "signature",
            Class::Network => "network",
            Class::Client => "client",
            Class::Credential => "credential",
            Class::Abstain => "abstain",
        }
    }

    pub fn parse(s: &str) -> Option<Class> {
        Some(match s {
            "ok" => Class::Ok,
            "server" => Class::Server,
            "signature" => Class::Signature,
            "network" => Class::Network,
            "client" => Class::Client,
            "credential" => Class::Credential,
            "abstain" => Class::Abstain,
            _ => return None,
        })
    }

    /// The per-probe status shown in the UI and stored in `checks.status`,
    /// which keeps the Go aggregator able to read rows written by this one.
    pub fn display_status(self) -> Status {
        match self {
            Class::Ok => Status::Ok,
            Class::Server | Class::Signature | Class::Network => Status::Down,
            Class::Client | Class::Credential => Status::Degraded,
            Class::Abstain => Status::None,
        }
    }
}

/// One classified observation from one probe.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    pub ts: i64,
    pub probe: String,
    pub region: String,
    pub class: Class,
    /// Total response time (v1) or time to first byte (v2).
    pub latency_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_code: Option<i64>,
    /// Human-readable detail: the error message or the matched signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The error signature that matched, for [`Class::Signature`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// Whether the probe could have seen error signatures in this response
    /// (v2 probes can; v1 probes only report what their binary knew).
    #[serde(default)]
    pub capable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cred_fp: Option<String>,
}

/// Classifies a legacy v1 result from its conclusion and error string, the
/// only facts a v1 probe sends. Also used for rows the Go aggregator stored.
pub fn from_v1(r: &v1::Result) -> Evidence {
    let (class, signature) = classify_v1(r.kind, r.status, r.http_code, &r.err);
    Evidence {
        ts: r.ts,
        probe: r.probe.clone(),
        region: r.region.clone(),
        class,
        latency_ms: r.latency,
        http_code: (r.http_code != 0).then_some(r.http_code),
        detail: (!r.err.is_empty()).then(|| r.err.clone()),
        signature,
        capable: false,
        cred_fp: None,
    }
}

/// The mapping behind [`from_v1`], exposed for stored rows.
pub fn classify_v1(kind: Kind, status: Status, http_code: i64, err: &str) -> (Class, Option<String>) {
    // Go probes since the 2026-12 hotfix detect this page themselves.
    if err.starts_with("Chobits") {
        return (Class::Signature, Some(crate::target::SIG_CHOBITS_MYSQL.into()));
    }
    let credential_refused = err == "marker missing" || err.starts_with("auth 40") || err.starts_with("redirect:");
    let class = match status {
        Status::Ok => Class::Ok,
        // A slow but healthy response: latency is judged separately.
        Status::Degraded if err == "slow" => Class::Ok,
        // The Go aggregator stored marker-missing samples as `none`.
        Status::None if credential_refused => Class::Credential,
        Status::None => Class::Abstain,
        _ if credential_refused && kind == Kind::Auth => Class::Credential,
        Status::Down if http_code >= 500 => Class::Server,
        Status::Down => Class::Network,
        Status::Degraded => Class::Client,
    };
    (class, None)
}

/// Classifies a v2 observation against the target it was made for. Mirrors
/// the order of the Go probe's `classify`, so both protocols agree wherever
/// both can see the same thing.
pub fn from_v2(probe: &str, region: &str, o: &v2::Observation, t: &Target, catalog: &Catalog) -> Evidence {
    let mut ev = Evidence {
        ts: o.ts,
        probe: probe.into(),
        region: region.into(),
        class: Class::Ok,
        latency_ms: o.timing.ttfb_ms.unwrap_or(o.timing.total_ms) as i64,
        http_code: o.http.as_ref().map(|h| h.code as i64),
        detail: None,
        signature: None,
        capable: true,
        cred_fp: o.cred_fp.clone(),
    };
    let auth = t.kind == Kind::Auth;
    if let Some(e) = &o.error {
        ev.detail = Some(format!("{}: {}", error_class_str(e.class), e.msg));
        ev.class = Class::Network;
        return ev;
    }
    let Some(http) = &o.http else {
        ev.class = Class::Abstain;
        ev.detail = Some("no response facts".into());
        return ev;
    };
    let code = http.code;
    let matched = |name: &str| o.matched.iter().any(|m| m == name);
    let error_sig = catalog.errors_for(t).map(|e| &e.signature.name).find(|n| matched(n));
    let (class, detail) = match code {
        500.. => (Class::Server, None),
        _ if error_sig.is_some() => {
            let name = error_sig.cloned().unwrap_or_default();
            ev.signature = Some(name.clone());
            (Class::Signature, Some(format!("signature {name}")))
        }
        401 | 403 if t.auth_errors => {
            (if auth { Class::Credential } else { Class::Client }, Some(format!("auth {code}")))
        }
        301 | 302 if t.redirects => {
            let to = http.location.clone().unwrap_or_default();
            (if auth { Class::Credential } else { Class::Client }, Some(format!("redirect: {to}")))
        }
        400.. => (Class::Client, None),
        _ => match t.marker {
            Some(m) if (200..300).contains(&code) && !matched(m) => {
                (if auth { Class::Credential } else { Class::Client }, Some("marker missing".into()))
            }
            _ => (Class::Ok, None),
        },
    };
    ev.class = class;
    ev.detail = detail;
    ev
}

pub fn error_class_str(c: ErrorClass) -> &'static str {
    match c {
        ErrorClass::Dns => "dns",
        ErrorClass::Connect => "connect",
        ErrorClass::Tls => "tls",
        ErrorClass::Timeout => "timeout",
        ErrorClass::Reset => "reset",
        ErrorClass::Http2 => "http2",
        ErrorClass::Body => "body",
        ErrorClass::Other => "other",
    }
}

#[cfg(test)]
mod tests {
    use bgs_proto::v2::{ErrorFacts, HttpFacts, Observation, Timing};

    use super::*;
    use crate::target::lookup;

    fn v1(kind: Kind, status: Status, code: i64, err: &str) -> Class {
        classify_v1(kind, status, code, err).0
    }

    #[test]
    fn v1_mapping() {
        use Class::*;
        use Kind::*;
        assert_eq!(v1(Auth, Status::Ok, 200, ""), Ok);
        assert_eq!(v1(Auth, Status::Degraded, 200, "slow"), Ok);
        assert_eq!(v1(Auth, Status::Degraded, 200, "marker missing"), Credential);
        assert_eq!(v1(Auth, Status::None, 200, "marker missing"), Credential);
        assert_eq!(v1(Auth, Status::Degraded, 401, "auth 401"), Credential);
        assert_eq!(v1(Auth, Status::Degraded, 302, "redirect: https://bgm.tv/login"), Credential);
        // A public endpoint answering 401 is not a credential problem.
        assert_eq!(v1(Guest, Status::Degraded, 401, "auth 401"), Client);
        assert_eq!(v1(Guest, Status::Down, 0, "Chobits: cannot connect to MySQL"), Signature);
        assert_eq!(v1(Guest, Status::Down, 502, ""), Server);
        assert_eq!(v1(Guest, Status::Down, 0, "context deadline exceeded"), Network);
        assert_eq!(v1(Guest, Status::Degraded, 429, ""), Client);
    }

    fn obs(code: Option<u16>, matched: &[&str]) -> Observation {
        Observation {
            domain: String::new(),
            kind: Kind::Guest,
            ts: 1000,
            http: code.map(|code| HttpFacts { code, location: None, body_len: 10 }),
            timing: Timing { ttfb_ms: Some(120), total_ms: 150 },
            error: None,
            matched: matched.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    fn v2(domain: &str, kind: Kind, o: &Observation) -> Evidence {
        from_v2("p", "jp", o, lookup(domain, kind).unwrap(), &Catalog::default())
    }

    #[test]
    fn v2_mapping() {
        use Kind::*;
        // The 2026-12-06 failure: an error page with HTTP 200 on a guest page.
        let e = v2("bgm.tv", Guest, &obs(Some(200), &["chobits_mysql"]));
        assert_eq!((e.class, e.signature.as_deref()), (Class::Signature, Some("chobits_mysql")));
        // ...and on a signed-in page, which also lacks the marker.
        assert_eq!(v2("bgm.tv", Auth, &obs(Some(200), &["chobits_mysql"])).class, Class::Signature);
        assert_eq!(v2("bgm.tv", Auth, &obs(Some(200), &["logout"])).class, Class::Ok);
        assert_eq!(v2("bgm.tv", Auth, &obs(Some(200), &[])).class, Class::Credential);
        assert_eq!(v2("bgm.tv", Auth, &obs(Some(302), &[])).class, Class::Credential);
        assert_eq!(v2("bgm.tv", Guest, &obs(Some(302), &[])).class, Class::Ok);
        assert_eq!(v2("api.bgm.tv", Auth, &obs(Some(401), &[])).class, Class::Credential);
        assert_eq!(v2("api.bgm.tv", Guest, &obs(Some(401), &[])).class, Class::Client);
        assert_eq!(v2("api.bgm.tv", Guest, &obs(Some(503), &[])).class, Class::Server);
        // JSON targets ignore HTML error signatures.
        assert_eq!(v2("api.bgm.tv", Guest, &obs(Some(200), &["chobits_mysql"])).class, Class::Ok);
        let mut o = obs(None, &[]);
        o.error = Some(ErrorFacts { class: ErrorClass::Timeout, msg: "15s".into() });
        let e = v2("api.bgm.tv", Auth, &o);
        assert_eq!((e.class, e.detail.as_deref()), (Class::Network, Some("timeout: 15s")));
        assert_eq!(e.latency_ms, 120);
    }
}
