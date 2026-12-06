//! The Go notifiers' golden transcripts (`crates/core/testdata/*_golden.json`,
//! recorded by the Go test suite before it was retired), replayed as engine
//! events. Times are masked the way the Go harness masked them.

use std::collections::BTreeMap;

use bgs_proto::{Kind, Status};
use regex::Regex;

use super::*;
use crate::engine::{Event, EventKind, Incident, IncidentType};

const BGM: (&str, Kind) = ("bgm.tv", Kind::Auth);
const BGT: (&str, Kind) = ("bangumi.tv", Kind::Auth);
const GUEST: (&str, Kind) = ("bgm.tv", Kind::Guest);
const API: (&str, Kind) = ("api.bgm.tv", Kind::Auth);
const NEXT: (&str, Kind) = ("next.bgm.tv/p1", Kind::Auth);

fn norm(s: &str) -> String {
    let dur = Regex::new(r"\d+ (小时|分|秒)( \d+ (分|秒))*").unwrap();
    let clock = Regex::new(r"(\d{2}-\d{2} )?\d{2}:\d{2}(:\d{2})?").unwrap();
    clock.replace_all(&dur.replace_all(s, "DUR"), "T").into_owned()
}

/// Drives one channel and records what a chat would have received, numbering
/// chat messages from 101 like the Go harness.
struct Harness {
    style: Style,
    state: AlertState,
    t: i64,
    next_event: i64,
    starts: BTreeMap<(String, Kind, IncidentType), i64>,
    chat_ids: BTreeMap<i64, i64>,
    next_chat: i64,
    log: Vec<String>,
}

impl Harness {
    fn new(style: Style) -> Self {
        Self {
            style,
            state: AlertState::default(),
            t: 1_796_500_000,
            next_event: 0,
            starts: BTreeMap::new(),
            chat_ids: BTreeMap::new(),
            next_chat: 100,
            log: vec![],
        }
    }

    /// One evaluation tick `secs` after the previous one.
    fn tick(&mut self, secs: i64, changes: &[((&str, Kind), EventKind, Status)]) {
        self.t += secs;
        let events: Vec<(i64, Event)> = changes
            .iter()
            .map(|((domain, kind), ev, current)| {
                self.event(domain, *kind, ev.clone(), IncidentType::Availability, *current)
            })
            .collect();
        self.feed(events);
    }

    fn event(&mut self, domain: &str, kind: Kind, ev: EventKind, ty: IncidentType, current: Status) -> (i64, Event) {
        let k = (domain.to_string(), kind, ty);
        let start = *self.starts.entry(k.clone()).or_insert(self.t - 40);
        let resolved = ev == EventKind::Resolved;
        if resolved {
            self.starts.remove(&k);
        }
        self.next_event += 1;
        let incident = Incident {
            r#type: ty,
            start_ts: start,
            end_ts: resolved.then_some(self.t - 180),
            last_bad_ts: self.t,
            status: current,
            current,
            ..Default::default()
        };
        (
            self.next_event,
            Event { ts: self.t, key: ComponentKey::new(domain, kind), kind: ev, incident: Some(incident) },
        )
    }

    fn feed(&mut self, events: Vec<(i64, Event)>) {
        for o in self.state.apply(self.style, &events, self.t) {
            self.deliver(o);
        }
    }

    fn deliver(&mut self, o: Out) {
        let mut line = match (o.op, self.style) {
            (Op::Send, Style::Telegram) => "sendMessage".to_string(),
            (Op::Edit, _) => format!("editMessageText message_id={}", self.chat_ids[&o.msg]),
            (Op::Send, Style::Qq) => "POST /v2/groups/GROUP/messages [QQBot T1] msg_type=0".to_string(),
        };
        if let Some(r) = o.reply_to {
            line += &match self.style {
                Style::Telegram => format!(" reply_to_message_id={}", self.chat_ids[&r]),
                Style::Qq => format!(" ref=REFIDX_{}", self.chat_ids[&r] - 100),
            };
        }
        if o.op == Op::Send {
            self.next_chat += 1;
            self.chat_ids.insert(o.msg, self.next_chat);
        }
        self.log.push(format!("{line}\n{}", norm(&o.text)));
    }
}

fn golden(file: &str, name: &str) -> Vec<String> {
    let all: BTreeMap<String, Option<Vec<String>>> = serde_json::from_str(
        &std::fs::read_to_string(format!("{}/testdata/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap(),
    )
    .unwrap();
    all[name].clone().unwrap_or_default().into_iter().filter(|l| !l.starts_with("token ")).collect()
}

use EventKind::*;
use Status::{Degraded, Down, Ok as Up};

#[test]
fn telegram_outage_merge_recover() {
    let mut h = Harness::new(Style::Telegram);
    h.tick(20, &[(BGM, Opened, Down)]);
    h.tick(40, &[(BGT, Opened, Down)]);
    h.tick(200, &[(BGM, Resolved, Up), (BGT, Resolved, Up)]);
    assert_eq!(h.log, golden("telegram_golden.json", "outage-merge-recover"));
}

#[test]
fn telegram_degraded_then_down_then_recover() {
    let mut h = Harness::new(Style::Telegram);
    h.tick(20, &[(BGM, Opened, Degraded)]);
    h.tick(40, &[(BGM, Escalated, Down)]);
    h.tick(200, &[(BGM, Resolved, Up)]);
    assert_eq!(h.log, golden("telegram_golden.json", "degraded-then-down-then-recover"));
}

#[test]
fn telegram_degraded_silent_recovery() {
    let mut h = Harness::new(Style::Telegram);
    h.tick(20, &[(BGT, Opened, Degraded)]);
    h.tick(200, &[(BGT, Resolved, Up)]);
    assert_eq!(h.log, golden("telegram_golden.json", "degraded-silent-recovery"));
}

#[test]
fn telegram_non_alertable() {
    let mut h = Harness::new(Style::Telegram);
    h.tick(20, &[(GUEST, Opened, Down), (API, Opened, Down), (NEXT, Opened, Down)]);
    h.tick(200, &[(GUEST, Resolved, Up), (API, Resolved, Up), (NEXT, Resolved, Up)]);
    assert!(h.log.is_empty());
    assert_eq!(golden("telegram_golden.json", "non-alertable"), Vec::<String>::new());
}

#[test]
fn telegram_outside_the_merge_window() {
    let mut h = Harness::new(Style::Telegram);
    h.tick(20, &[(BGM, Opened, Down)]);
    h.tick(80, &[(BGT, Opened, Down)]);
    h.tick(200, &[(BGM, Resolved, Up)]);
    h.tick(200, &[(BGT, Resolved, Up)]);
    assert_eq!(h.log, golden("telegram_golden.json", "no-merge-window"));
}

#[test]
fn telegram_recoveries_merge_by_editing() {
    let mut h = Harness::new(Style::Telegram);
    h.tick(20, &[(BGM, Opened, Down), (BGT, Opened, Down)]);
    h.tick(200, &[(BGM, Resolved, Up)]);
    h.tick(20, &[(BGT, Resolved, Up)]);
    let got: Vec<&str> = h.log.iter().map(|l| l.lines().next().unwrap()).collect();
    // One outage message with both lines (sent once, not sent-then-edited),
    // one recovery, extended in place.
    assert_eq!(got, ["sendMessage", "sendMessage reply_to_message_id=101", "editMessageText message_id=102"]);
    assert!(h.log[0].contains("bgm.tv</b> 中断\n🔴 <b>bangumi.tv"));
    assert!(h.log[2].contains("<b>bgm.tv、bangumi.tv</b> 恢复正常"));
}

#[test]
fn qq_transcripts_match_go() {
    type Scenario = fn(&mut Harness);
    let cases: [(&str, Scenario); 7] = [
        ("same-cycle-batch", |h| {
            h.tick(20, &[(BGM, Opened, Down), (BGT, Opened, Down)]);
            h.tick(200, &[(BGM, Resolved, Up), (BGT, Resolved, Up)]);
        }),
        ("cross-cycle-no-merge", |h| {
            h.tick(20, &[(BGM, Opened, Down)]);
            h.tick(40, &[(BGT, Opened, Down)]);
            h.tick(200, &[(BGM, Resolved, Up), (BGT, Resolved, Up)]);
        }),
        ("staggered-recovery", |h| {
            h.tick(20, &[(BGM, Opened, Down), (BGT, Opened, Down)]);
            h.tick(200, &[(BGM, Resolved, Up)]);
            h.tick(40, &[(BGT, Resolved, Up)]);
        }),
        ("degraded-then-down-then-recover", |h| {
            h.tick(20, &[(BGM, Opened, Degraded)]);
            h.tick(40, &[(BGM, Escalated, Down)]);
            h.tick(200, &[(BGM, Resolved, Up)]);
        }),
        ("degraded-silent-recovery", |h| {
            h.tick(20, &[(BGT, Opened, Degraded)]);
            h.tick(200, &[(BGT, Resolved, Up)]);
        }),
        ("mixed-group", |h| {
            h.tick(20, &[(BGM, Opened, Down), (BGT, Opened, Degraded)]);
            h.tick(200, &[(BGT, Resolved, Up)]);
            h.tick(40, &[(BGM, Resolved, Up)]);
        }),
        ("mixed-group-down-recovers-first", |h| {
            h.tick(20, &[(BGM, Opened, Down), (BGT, Opened, Degraded)]);
            h.tick(200, &[(BGM, Resolved, Up)]);
            h.tick(40, &[(BGT, Resolved, Up)]);
        }),
    ];
    for (name, run) in cases {
        let mut h = Harness::new(Style::Qq);
        run(&mut h);
        assert_eq!(h.log, golden("qq_golden.json", name), "{name}");
    }
}

#[test]
fn deescalation_is_silent_and_the_recovery_still_announced() {
    let mut h = Harness::new(Style::Qq);
    h.tick(20, &[(BGM, Opened, Down)]);
    h.tick(200, &[(BGM, Deescalated, Degraded)]);
    h.tick(200, &[(BGM, Escalated, Down)]);
    h.tick(200, &[(BGM, Resolved, Up)]);
    assert_eq!(h.log.len(), 2, "{:#?}", h.log);
    assert!(h.log[1].contains("ref=REFIDX_1") && h.log[1].contains("活了"));
}

#[test]
fn slow_incidents_read_as_degraded() {
    let mut h = Harness::new(Style::Telegram);
    h.t += 20;
    let e = h.event("bgm.tv", Kind::Auth, Opened, IncidentType::Slow, Degraded);
    h.feed(vec![e]);
    // An availability incident on top escalates; resolving only the slow one
    // changes nothing; resolving both recovers.
    h.t += 200;
    let e = h.event("bgm.tv", Kind::Auth, Opened, IncidentType::Availability, Down);
    h.feed(vec![e]);
    h.t += 200;
    let e = h.event("bgm.tv", Kind::Auth, Resolved, IncidentType::Slow, Up);
    h.feed(vec![e]);
    assert_eq!(h.log.len(), 2);
    h.t += 200;
    let e = h.event("bgm.tv", Kind::Auth, Resolved, IncidentType::Availability, Up);
    h.feed(vec![e]);
    assert_eq!(h.log.len(), 3);
    assert!(
        h.log[0].contains("有点不对劲")
            && h.log[1].contains("可能Boom了")
            && h.log[2].contains("reply_to_message_id=102")
    );
}

#[test]
fn seeded_outages_recover_without_a_quote_and_stale_events_stay_quiet() {
    let open = [Incident { start_ts: 1_796_499_000, current: Down, status: Down, ..Default::default() }];
    let key = ComponentKey::new("bgm.tv", Kind::Auth);
    let mut h = Harness::new(Style::Qq);
    h.state = AlertState::seeded(10, [(&key, &open[..])]);
    assert_eq!(h.state.open_outages(), 1);
    h.next_event = 10;
    h.tick(1000, &[(BGM, Resolved, Up)]);
    assert_eq!(h.log, golden("qq_golden.json", "restart-restore"));
    assert_eq!(h.state.cursor, 11);

    // A backlog: the outage and its recovery both happened long ago.
    let mut h = Harness::new(Style::Telegram);
    let mut events = vec![h.event("bgm.tv", Kind::Auth, Opened, IncidentType::Availability, Down)];
    h.t += 300;
    events.push(h.event("bgm.tv", Kind::Auth, Resolved, IncidentType::Availability, Up));
    assert!(h.state.apply(Style::Telegram, &events, h.t + STALE_AFTER + 1).is_empty());
    assert_eq!(h.state.open_outages(), 0);
    assert_eq!(h.state.cursor, 2);
}

#[test]
fn state_round_trips_through_json() {
    let mut h = Harness::new(Style::Telegram);
    h.tick(20, &[(BGM, Opened, Degraded), (BGT, Opened, Down)]);
    let json = serde_json::to_string(&h.state).unwrap();
    let back: AlertState = serde_json::from_str(&json).unwrap();
    assert_eq!(back, h.state);
}
