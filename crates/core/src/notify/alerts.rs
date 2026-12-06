//! Turns engine events into chat messages for one channel.
//!
//! The engine already debounced and decided everything; what is left is the
//! Go notifiers' presentation rules, kept as they were:
//!
//! - Only alertable components (authenticated main sites) are announced.
//! - A component going bad is an outage line: 🔴 down or 🟡 degraded. A
//!   degraded outage escalating to down is announced again on its own.
//! - Falling from down to degraded says nothing.
//! - A recovery replies to the message that announced the outage. Recoveries
//!   of degraded-only outages stay silent: "有点不对劲" posts never get a
//!   "活了" follow-up.
//! - Telegram edits new outages (and recoveries) into the previous message
//!   while it is younger than [`MERGE_WINDOW`]; QQ cannot edit, so it posts
//!   one outage and one recovery message per evaluation tick.
//!
//! Messages are numbered per channel ([`Out::msg`]); an edit carries the
//! number of the message it rewrites and a reply names the message it quotes.
//! The sender resolves numbers to the chat's own ids, so this stays pure.

use std::collections::BTreeMap;

use bgs_proto::Status;
use serde::{Deserialize, Serialize};

use super::format::{self, OutageLine, Style};
use crate::engine::{Event, EventKind, IncidentType};
use crate::target::{self, ComponentKey};

/// An open outage or recovery message takes new lines for this long.
pub const MERGE_WINDOW: i64 = 60;
/// Events this old when processed (a backlog after downtime) only update
/// state: announcing a long-gone outage helps nobody.
pub const STALE_AFTER: i64 = 900;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Send,
    Edit,
}

/// A message to deliver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Out {
    /// Channel-local message number; edits reuse the number they rewrite.
    pub msg: i64,
    pub op: Op,
    /// Message number to quote.
    pub reply_to: Option<i64>,
    pub text: String,
    /// The engine event that caused it.
    pub event_id: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Comp {
    domain: String,
    /// Severity of each open incident.
    open: BTreeMap<IncidentType, Status>,
    /// When the current episode began.
    started: i64,
    /// What the channel was last told: `Ok` until an outage is announced.
    announced: Status,
    /// The outage message announcing it; `None` when it was taken over
    /// silently.
    group: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Group {
    opened_ts: i64,
    entries: Vec<(String, String, Status)>, // (component, domain, status)
}

impl Group {
    fn has_down(&self) -> bool {
        self.entries.iter().any(|e| e.2 == Status::Down)
    }

    fn render(&self, style: Style) -> String {
        let lines: Vec<OutageLine<'_>> =
            self.entries.iter().map(|(_, domain, status)| OutageLine { domain, status: *status }).collect();
        format::outage(style, self.opened_ts, &lines)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Recovery {
    msg: i64,
    opened_ts: i64,
    started: i64,
    recovered: i64,
    domains: Vec<String>,
    max_dur: i64,
}

impl Recovery {
    fn render(&self, style: Style) -> String {
        format::recovery(style, self.started, self.recovered, &self.domains, self.max_dur)
    }
}

/// One channel's announcement state. Persisted after every batch, together
/// with the messages it produced.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AlertState {
    /// The last engine event consumed.
    pub cursor: i64,
    next_msg: i64,
    comps: BTreeMap<String, Comp>,
    groups: BTreeMap<i64, Group>,
    /// Telegram: the newest outage message, while it can take more lines.
    active_group: Option<i64>,
    active_recovery: Option<Recovery>,
}

struct Recovered {
    domain: String,
    started: i64,
    at: i64,
    reply_to: Option<i64>,
}

impl AlertState {
    /// A fresh channel takes over what is already open without announcing
    /// it, so a recovery can still be announced (Go's restart behaviour).
    pub fn seeded<'a>(
        cursor: i64,
        open: impl IntoIterator<Item = (&'a ComponentKey, &'a [crate::engine::Incident])>,
    ) -> Self {
        let mut s = AlertState { cursor, next_msg: 1, ..Default::default() };
        for (key, incidents) in open {
            if !target::alertable(&key.domain, key.kind) || incidents.is_empty() {
                continue;
            }
            let open: BTreeMap<IncidentType, Status> = incidents.iter().map(|i| (i.r#type, i.current)).collect();
            let announced = worst(&open);
            if !announced.is_incident() {
                continue;
            }
            let started = incidents.iter().map(|i| i.start_ts).min().unwrap_or_default();
            s.comps.insert(key.to_string(), Comp { domain: key.domain.clone(), open, started, announced, group: None });
        }
        s
    }

    /// Whether any announced outage is still open.
    pub fn open_outages(&self) -> usize {
        self.comps.values().filter(|c| c.announced.is_incident()).count()
    }

    /// Consumes `events` (ascending ids; one evaluation tick shares a `ts`)
    /// at wall-clock `now`, returning what to post.
    pub fn apply(&mut self, style: Style, events: &[(i64, Event)], now: i64) -> Vec<Out> {
        if self.next_msg == 0 {
            self.next_msg = 1;
        }
        let mut out = Vec::new();
        let mut i = 0;
        while i < events.len() {
            let ts = events[i].1.ts;
            let mut j = i;
            while j < events.len() && events[j].1.ts == ts {
                j += 1;
            }
            self.tick(style, ts, &events[i..j], now, &mut out);
            i = j;
        }
        out
    }

    fn tick(&mut self, style: Style, ts: i64, events: &[(i64, Event)], now: i64, out: &mut Vec<Out>) {
        let stale = now - ts > STALE_AFTER;
        let mut outages: Vec<(String, Status, bool, i64)> = Vec::new(); // (component, status, separate, event)
        let mut recovered: Vec<(Recovered, i64)> = Vec::new();
        // Page order, so lines and recovered domains read "bgm.tv、bangumi.tv".
        let mut events: Vec<&(i64, Event)> = events.iter().collect();
        events.sort_by_key(|(_, e)| target::position(&e.key.domain, e.key.kind));
        for (id, e) in events {
            self.cursor = self.cursor.max(*id);
            if !target::alertable(&e.key.domain, e.key.kind) {
                continue;
            }
            let Some(inc) = &e.incident else { continue };
            let key = e.key.to_string();
            let comp = self.comps.entry(key.clone()).or_insert_with(|| Comp {
                domain: e.key.domain.clone(),
                announced: Status::Ok,
                ..Default::default()
            });
            let was_open = !comp.open.is_empty();
            match e.kind {
                EventKind::Opened | EventKind::Reopened | EventKind::Escalated | EventKind::Deescalated => {
                    comp.open.insert(inc.r#type, inc.current);
                }
                EventKind::Resolved => {
                    comp.open.remove(&inc.r#type);
                }
                _ => continue,
            }
            if !was_open && !comp.open.is_empty() {
                // A relapse is announced as a new outage, so it is timed as one.
                comp.started = if e.kind == EventKind::Reopened { e.ts } else { inc.start_ts };
            }
            let now_status = worst(&comp.open);
            let before = comp.announced;
            match (before.is_incident(), now_status) {
                (false, s) if s.is_incident() => {
                    comp.announced = s;
                    comp.group = None;
                    if !stale {
                        outages.push((key.clone(), s, false, *id));
                    }
                }
                (true, Status::Down) if before == Status::Degraded => {
                    let group = comp.group.take();
                    comp.announced = Status::Down;
                    self.detach(&key, group);
                    if !stale {
                        outages.push((key.clone(), Status::Down, true, *id));
                    }
                }
                (true, s) if !s.is_incident() => {
                    let comp = self.comps.remove(&key).expect("component present");
                    let silent = comp.announced == Status::Degraded
                        && comp.group.and_then(|g| self.groups.get(&g)).is_none_or(|g| !g.has_down());
                    self.detach(&key, comp.group);
                    if silent || stale {
                        continue;
                    }
                    let at = inc.end_ts.unwrap_or(e.ts);
                    recovered.push((
                        Recovered { domain: comp.domain, started: comp.started, at, reply_to: comp.group },
                        *id,
                    ));
                }
                // Down falling to degraded, or no change: nothing to say.
                _ => {}
            }
            if self.comps.get(&key).is_some_and(|c| c.open.is_empty() && !c.announced.is_incident()) {
                self.comps.remove(&key);
            }
        }
        if !outages.is_empty() {
            self.announce_outages(style, ts, outages, out);
        }
        if !recovered.is_empty() {
            self.announce_recoveries(style, ts, recovered, out);
        }
    }

    fn announce_outages(
        &mut self,
        style: Style,
        ts: i64,
        outages: Vec<(String, Status, bool, i64)>,
        out: &mut Vec<Out>,
    ) {
        match style {
            Style::Qq => {
                let msg = self.alloc();
                let mut g = Group { opened_ts: ts, entries: vec![] };
                for (key, status, _, _) in &outages {
                    let comp = self.comps.get_mut(key).expect("component present");
                    comp.group = Some(msg);
                    g.entries.push((key.clone(), comp.domain.clone(), *status));
                }
                push(
                    out,
                    Out { msg, op: Op::Send, reply_to: None, text: g.render(style), event_id: Some(outages[0].3) },
                );
                self.groups.insert(msg, g);
            }
            Style::Telegram => {
                for (key, status, separate, event) in outages {
                    let domain = self.comps[&key].domain.clone();
                    let merge = self
                        .active_group
                        .and_then(|m| self.groups.get(&m).map(|g| (m, g)))
                        .filter(|(_, g)| ts - g.opened_ts < MERGE_WINDOW && !(separate && !g.has_down()))
                        .map(|(m, _)| m);
                    let (msg, op) = match merge {
                        Some(m) => (m, Op::Edit),
                        None => {
                            let m = self.alloc();
                            self.groups.insert(m, Group { opened_ts: ts, entries: vec![] });
                            self.active_group = Some(m);
                            (m, Op::Send)
                        }
                    };
                    let g = self.groups.get_mut(&msg).expect("group present");
                    g.entries.push((key.clone(), domain, status));
                    let text = g.render(style);
                    self.comps.get_mut(&key).expect("component present").group = Some(msg);
                    push(out, Out { msg, op, reply_to: None, text, event_id: Some(event) });
                }
            }
        }
    }

    fn announce_recoveries(&mut self, style: Style, ts: i64, rs: Vec<(Recovered, i64)>, out: &mut Vec<Out>) {
        let event_id = Some(rs[0].1);
        let reply_to = rs.iter().find_map(|(r, _)| r.reply_to);
        let mut add = Recovery {
            msg: 0,
            opened_ts: ts,
            started: rs.iter().map(|(r, _)| r.started).min().unwrap_or(ts),
            recovered: rs.iter().map(|(r, _)| r.at).max().unwrap_or(ts),
            domains: rs.iter().map(|(r, _)| r.domain.clone()).collect(),
            max_dur: rs.iter().map(|(r, _)| r.at - r.started).max().unwrap_or(0),
        };
        if style == Style::Telegram
            && let Some(prev) = self.active_recovery.as_ref().filter(|p| ts - p.opened_ts < MERGE_WINDOW)
        {
            let mut next = prev.clone();
            next.domains.extend(add.domains);
            next.started = next.started.min(add.started);
            next.recovered = next.recovered.max(add.recovered);
            next.max_dur = next.max_dur.max(add.max_dur);
            push(out, Out { msg: next.msg, op: Op::Edit, reply_to: None, text: next.render(style), event_id });
            self.active_recovery = Some(next);
            return;
        }
        add.msg = self.alloc();
        push(out, Out { msg: add.msg, op: Op::Send, reply_to, text: add.render(style), event_id });
        if style == Style::Telegram {
            self.active_recovery = Some(add);
        }
    }

    /// Removes a component's line from its outage message (the text is not
    /// rewritten; later merges render without it).
    fn detach(&mut self, key: &str, group: Option<i64>) {
        let Some(m) = group else { return };
        let Some(g) = self.groups.get_mut(&m) else { return };
        g.entries.retain(|e| e.0 != key);
        if g.entries.is_empty() {
            self.groups.remove(&m);
            if self.active_group == Some(m) {
                self.active_group = None;
            }
        }
    }

    fn alloc(&mut self) -> i64 {
        let m = self.next_msg;
        self.next_msg += 1;
        m
    }
}

/// The announced severity of a set of open incidents: slow incidents and
/// degraded availability are both "degraded".
fn worst(open: &BTreeMap<IncidentType, Status>) -> Status {
    open.values().filter(|s| s.is_incident()).fold(Status::Ok, |w, s| w.worst(*s))
}

/// Appends `o`, folding an edit into a not-yet-delivered message of the same
/// batch, so one batch never sends a message and immediately rewrites it.
fn push(out: &mut Vec<Out>, o: Out) {
    if o.op == Op::Edit
        && let Some(prev) = out.iter_mut().rev().find(|p| p.msg == o.msg)
    {
        prev.text = o.text;
        return;
    }
    out.push(o);
}

#[cfg(test)]
mod tests;
