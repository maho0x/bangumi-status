use super::*;
use crate::evidence::Class;
use bgs_proto::Kind;

const T0: i64 = 1_796_486_400;
const TICK: i64 = 20;

fn active(_: &str) -> Standing {
    Standing::Active
}

struct Fleet {
    probes: Vec<(String, String, bool)>, // name, region, v2-capable
}

impl Fleet {
    /// `n` v1 probes spread over regions.
    fn v1(n: usize) -> Self {
        let regions = ["jp", "hk", "us", "sg", "gb", "fr", "tw", "lt"];
        Self { probes: (0..n).map(|i| (format!("p{i:02}"), regions[i % regions.len()].to_string(), false)).collect() }
    }

    fn with_v2(mut self, names: &[(&str, &str)]) -> Self {
        self.probes.extend(names.iter().map(|(n, r)| (n.to_string(), r.to_string(), true)));
        self
    }
}

fn ev(ts: i64, probe: &str, region: &str, capable: bool, class: Class, latency: i64) -> Evidence {
    Evidence {
        ts,
        probe: probe.into(),
        region: region.into(),
        class,
        latency_ms: latency,
        http_code: None,
        detail: None,
        signature: (class == Class::Signature).then(|| "chobits_mysql".into()),
        capable,
        cred_fp: None,
    }
}

/// Simulates `minutes` of 60 s probe rounds, staggered within each minute.
/// `f(minute, probe_index) -> (class, latency)` decides each observation.
fn run(fleet: &Fleet, minutes: i64, p: &Params, f: impl Fn(i64, usize) -> (Class, i64)) -> Replay<'static> {
    let params: &'static Params = Box::leak(Box::new(p.clone()));
    let mut r = Replay::new(ComponentKey::new("api.bgm.tv", Kind::Auth), TICK, &active, params);
    let n = fleet.probes.len() as i64;
    for m in 0..minutes {
        for (i, (name, region, capable)) in fleet.probes.iter().enumerate() {
            let ts = T0 + m * 60 + (i as i64 * 59) / n.max(1);
            let (class, latency) = f(m, i);
            r.observe(ev(ts, name, region, *capable, class, latency));
        }
    }
    r.advance(T0 + minutes * 60);
    r
}

fn kinds(r: &Replay<'_>) -> Vec<String> {
    r.events
        .iter()
        .map(|e| match &e.kind {
            EventKind::CredentialInvalid { probe } => format!("credential_invalid:{probe}"),
            EventKind::CredentialRestored { probe } => format!("credential_restored:{probe}"),
            k => format!("{k:?}").to_lowercase(),
        })
        .collect()
}

#[test]
fn outage_opens_after_debounce_and_resolves_after_hold() {
    let fleet = Fleet::v1(13);
    let r = run(&fleet, 20, &Params::default(), |m, _| {
        (if (5..10).contains(&m) { Class::Network } else { Class::Ok }, 300)
    });
    assert_eq!(kinds(&r), ["opened", "resolved"]);
    let inc = r.events[1].incident.as_ref().unwrap();
    assert_eq!(inc.status, Status::Down);
    assert_eq!(inc.reason, "network");
    assert_eq!((inc.peak_down, inc.peak_total), (13, 13));
    // Opened within a minute of the outage, resolved at the first healthy tally.
    assert!(inc.start_ts >= T0 + 5 * 60 && inc.start_ts <= T0 + 6 * 60, "{}", inc.start_ts - T0);
    let end = inc.end_ts.unwrap();
    assert!((T0 + 10 * 60..=T0 + 11 * 60).contains(&end), "{}", end - T0);
    // The resolution itself waited for the 180 s hold.
    assert!(r.events[1].ts >= end + 180);
}

/// 2026-12-06 10:15 onwards: three probes with an expired API token answer
/// 401, a few more are merely slow, and a few time out. The Go rollup counted
/// all of them as bad votes and crossed the 2/3 quorum ~36 times an hour.
#[test]
fn expired_tokens_and_slow_probes_do_not_flap() {
    let fleet = Fleet::v1(13);
    let r = run(&fleet, 60, &Params::default(), |m, i| match i {
        0..=2 => (Class::Credential, 200),
        3..=5 => (Class::Ok, 6_500), // v1 "slow": healthy but slow
        6..=8 if m % 3 == 0 => (Class::Network, 15_000),
        _ => (Class::Ok, 900),
    });
    let ks = kinds(&r);
    assert!(!ks.iter().any(|k| k == "opened"), "{ks:?}");
    assert_eq!(
        ks.iter().filter(|k| k.starts_with("credential_invalid")).cloned().collect::<Vec<_>>(),
        ["credential_invalid:p00", "credential_invalid:p01", "credential_invalid:p02"]
    );
    let view = r.engine.view();
    assert_eq!(view.status, Status::Ok);
    assert_eq!(r.engine.excluded("p00", T0 + 3600, Standing::Active, &Params::default()), Some("credential"));
}

/// The same fleet under the Go rule, for contrast: it flaps.
#[test]
fn go_rule_would_have_flapped() {
    let mut flips = 0;
    let mut last = false;
    for m in 0..60 {
        let bad = 3 + 3 + if m % 3 == 0 { 3 } else { 0 };
        let now = bad >= crate::quorum(13);
        flips += i32::from(now && !last);
        last = now;
    }
    assert!(flips >= 15, "{flips}");
}

/// 2026-12-06 04:18–10:15: Bangumi served "Chobits said: can not connect to
/// MySQL server" with HTTP 200. Legacy probes cannot read bodies and reported
/// the guest pages healthy; two signature-capable probes are enough.
#[test]
fn error_page_with_http_200_is_an_outage() {
    let fleet = Fleet::v1(11).with_v2(&[("v2-jp", "jp"), ("v2-us", "us")]);
    let r = run(&fleet, 30, &Params::default(), |m, i| {
        if (5..20).contains(&m) && i >= 11 { (Class::Signature, 300) } else { (Class::Ok, 300) }
    });
    assert_eq!(kinds(&r), ["opened", "resolved"]);
    let inc = r.events[0].incident.as_ref().unwrap();
    assert_eq!((inc.status, inc.reason.as_str()), (Status::Down, "signature:chobits_mysql"));
}

#[test]
fn a_single_signature_hit_is_not_enough() {
    let fleet = Fleet::v1(11).with_v2(&[("v2-jp", "jp"), ("v2-us", "us"), ("v2-sg", "sg")]);
    let r = run(&fleet, 20, &Params::default(), |m, i| {
        if (5..15).contains(&m) && i == 11 { (Class::Signature, 300) } else { (Class::Ok, 300) }
    });
    assert!(kinds(&r).is_empty(), "{:?}", kinds(&r));
}

#[test]
fn flapping_collapses_into_one_incident() {
    let fleet = Fleet::v1(13);
    // Bad every other minute for 20 minutes.
    let r =
        run(&fleet, 40, &Params::default(), |m, _| (if m < 20 && m % 2 == 0 { Class::Server } else { Class::Ok }, 300));
    assert_eq!(kinds(&r), ["opened", "resolved"]);
}

#[test]
fn relapse_soon_after_recovery_reopens_the_same_incident() {
    let fleet = Fleet::v1(13);
    let r = run(&fleet, 40, &Params::default(), |m, _| {
        (if (5..8).contains(&m) || (14..17).contains(&m) { Class::Network } else { Class::Ok }, 300)
    });
    assert_eq!(kinds(&r), ["opened", "resolved", "reopened", "resolved"]);
    let first = r.events[0].incident.as_ref().unwrap().start_ts;
    assert_eq!(r.events[3].incident.as_ref().unwrap().start_ts, first);
}

#[test]
fn lost_coverage_keeps_the_incident_open() {
    let fleet = Fleet::v1(13);
    let r = run(&fleet, 40, &Params::default(), |m, _| match m {
        5..10 => (Class::Network, 300),
        10..25 => (Class::Abstain, 300),
        _ => (Class::Ok, 300),
    });
    assert_eq!(kinds(&r), ["opened", "coveragelost", "coveragerestored", "resolved"]);
    let inc = r.events[3].incident.as_ref().unwrap();
    assert!(inc.end_ts.unwrap() >= T0 + 25 * 60, "recovery waited for coverage");
}

#[test]
fn degraded_escalates_within_one_incident() {
    let fleet = Fleet::v1(13);
    let r = run(&fleet, 30, &Params::default(), |m, _| match m {
        5..10 => (Class::Client, 300),
        10..15 => (Class::Network, 300),
        15..18 => (Class::Client, 300),
        _ => (Class::Ok, 300),
    });
    assert_eq!(kinds(&r), ["opened", "escalated", "deescalated", "resolved"]);
    assert_eq!(r.events[3].incident.as_ref().unwrap().status, Status::Down);
}

/// When the whole fleet's credentials are refused at once it is the login
/// system, not thirteen expired cookies.
#[test]
fn fleet_wide_refusal_is_an_auth_incident() {
    let fleet = Fleet::v1(13);
    let r = run(&fleet, 30, &Params::default(), |m, _| {
        (if (10..20).contains(&m) { Class::Credential } else { Class::Ok }, 300)
    });
    let ks = kinds(&r);
    assert_eq!(ks, ["opened", "resolved"], "{ks:?}");
    let inc = r.events[0].incident.as_ref().unwrap();
    assert_eq!((inc.status, inc.reason.as_str()), (Status::Degraded, "credential"));
}

#[test]
fn slowness_is_judged_on_the_fleet_median() {
    let fleet = Fleet::v1(13);
    // Five slow probes never make the median slow.
    let r = run(&fleet, 20, &Params::default(), |_, i| (Class::Ok, if i < 5 { 9_000 } else { 400 }));
    assert!(kinds(&r).is_empty());
    // The whole fleet slow for 10 minutes does.
    let r = run(&fleet, 30, &Params::default(), |m, _| (Class::Ok, if (5..15).contains(&m) { 7_000 } else { 400 }));
    assert_eq!(kinds(&r), ["opened", "resolved"]);
    let inc = r.events[0].incident.as_ref().unwrap();
    assert_eq!((inc.r#type, inc.status), (IncidentType::Slow, Status::Degraded));
}

#[test]
fn cn_and_probation_never_vote() {
    let mut fleet = Fleet::v1(2);
    fleet.probes.push(("cn-1".into(), "cn".into(), false));
    let r = run(&fleet, 10, &Params::default(), |_, i| (if i == 2 { Class::Network } else { Class::Ok }, 300));
    assert!(kinds(&r).is_empty());
    assert_eq!(r.engine.view().status, Status::Ok);
}

#[test]
fn state_round_trips_through_json() {
    let fleet = Fleet::v1(13);
    let r = run(&fleet, 8, &Params::default(), |m, _| (if m >= 5 { Class::Network } else { Class::Ok }, 300));
    let json = serde_json::to_string(&r.engine).unwrap();
    let back: ComponentEngine = serde_json::from_str(&json).unwrap();
    assert_eq!(back, r.engine);
    assert!(back.open_incident().is_some());
}
