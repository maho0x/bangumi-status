//! Speaking v1 to an aggregator that has no v2 endpoints yet (the Go one).
//!
//! Observations are classified with the same core rules the Rust aggregator
//! uses, then rendered as the conclusions and error strings Go probes sent,
//! so a Rust probe can replace a Go probe before the aggregator is switched.

use bgs_core::evidence::{self, Class};
use bgs_core::target::{self, CAPTURE_ONLINE, Catalog, SIG_CHOBITS_MYSQL};
use bgs_proto::v2::Observation;
use bgs_proto::{Status, v1};

/// Go probes reported a healthy response slower than this as degraded.
const SLOW_MS: u32 = 5000;

pub fn payload(probe: &str, region: &str, obs: &[Observation]) -> v1::IngestPayload {
    let catalog = Catalog::default();
    let mut p = v1::IngestPayload {
        probe: probe.into(),
        region: region.into(),
        results: Vec::with_capacity(obs.len()),
        online_count: 0,
        online_ts: 0,
    };
    for o in obs {
        let Some(t) = target::lookup(&o.domain, o.kind) else { continue };
        let ev = evidence::from_v2(probe, region, o, t, &catalog);
        let code = o.http.as_ref().map_or(0, |h| h.code as i64);
        let (status, err) = match ev.class {
            Class::Ok if o.timing.total_ms > SLOW_MS => (Status::Degraded, "slow".to_string()),
            Class::Ok => (Status::Ok, String::new()),
            Class::Server => (Status::Down, String::new()),
            Class::Signature if ev.signature.as_deref() == Some(SIG_CHOBITS_MYSQL) => {
                (Status::Down, "Chobits: cannot connect to MySQL".to_string())
            }
            Class::Signature | Class::Network => (Status::Down, ev.detail.unwrap_or_default()),
            Class::Client | Class::Credential => (Status::Degraded, ev.detail.unwrap_or_default()),
            Class::Abstain => continue,
        };
        if t.online
            && code == 200
            && let Some(n) = o.captures.get(CAPTURE_ONLINE).and_then(|v| v.parse::<i64>().ok())
            && p.online_count == 0
        {
            (p.online_count, p.online_ts) = (n, o.ts);
        }
        p.results.push(v1::Result {
            ts: o.ts,
            probe: probe.into(),
            region: region.into(),
            domain: o.domain.clone(),
            kind: o.kind,
            status,
            latency: o.timing.total_ms as i64,
            http_code: code,
            err,
        });
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use bgs_proto::Kind;
    use bgs_proto::v2::{ErrorClass, ErrorFacts, HttpFacts, Timing};

    fn obs(domain: &str, kind: Kind, code: Option<u16>, total_ms: u32) -> Observation {
        Observation {
            domain: domain.into(),
            kind,
            ts: 100,
            http: code.map(|code| HttpFacts { code, location: None, body_len: 10 }),
            timing: Timing { ttfb_ms: Some(10), total_ms },
            ..Observation::default()
        }
    }

    /// The strings the Go aggregator (and the Rust `classify_v1`) expect.
    #[test]
    fn renders_go_conclusions() {
        let mut ok = obs("bgm.tv", Kind::Auth, Some(200), 300);
        ok.matched = vec!["logout".into()];
        let mut slow = ok.clone();
        slow.timing.total_ms = 6000;
        let marker = obs("bgm.tv", Kind::Auth, Some(200), 300);
        let mut chobits = obs("bgm.tv", Kind::Guest, Some(200), 300);
        chobits.matched = vec![SIG_CHOBITS_MYSQL.into()];
        let mut redirect = obs("bangumi.tv", Kind::Auth, Some(302), 100);
        redirect.http.as_mut().unwrap().location = Some("/login".into());
        let mut online = obs("bangumi.tv", Kind::Auth, Some(200), 300);
        online.matched = vec!["logout".into()];
        online.captures.insert(CAPTURE_ONLINE.into(), "61234".into());
        let mut timeout = obs("api.bgm.tv", Kind::Guest, None, 15000);
        timeout.error = Some(ErrorFacts { class: ErrorClass::Timeout, msg: "operation timed out".into() });
        let unknown = obs("example.com", Kind::Guest, Some(200), 1);

        let p = payload(
            "p",
            "jp",
            &[
                ok,
                slow,
                marker,
                chobits,
                redirect,
                online,
                obs("api.bgm.tv", Kind::Auth, Some(401), 100),
                obs("next.bgm.tv/p1", Kind::Guest, Some(503), 100),
                timeout,
                unknown,
            ],
        );
        let got: Vec<(Status, &str, i64)> = p.results.iter().map(|r| (r.status, r.err.as_str(), r.http_code)).collect();
        assert_eq!(
            got,
            [
                (Status::Ok, "", 200),
                (Status::Degraded, "slow", 200),
                (Status::Degraded, "marker missing", 200),
                (Status::Down, "Chobits: cannot connect to MySQL", 200),
                (Status::Degraded, "redirect: /login", 302),
                (Status::Ok, "", 200),
                (Status::Degraded, "auth 401", 401),
                (Status::Down, "", 503),
                (Status::Down, "timeout: operation timed out", 0),
            ]
        );
        assert_eq!((p.online_count, p.online_ts), (61234, 100));
        // And the Rust aggregator reads them back as the same evidence.
        for r in &p.results {
            let (class, _) = evidence::classify_v1(r.kind, r.status, r.http_code, &r.err);
            assert_ne!(class, Class::Abstain);
        }
    }
}
