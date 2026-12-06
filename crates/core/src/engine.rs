//! The per-component state machine: the only place that decides whether a
//! component is up. The status page, the incident archive, uptime and every
//! chat notifier consume its [`Event`]s instead of re-deriving status.
//!
//! Each evaluation (every 20 s live, or on a simulated clock in replay):
//!
//! 1. **Credential health.** A probe whose credential keeps being refused while
//!    the rest of the fleet is healthy is marked invalid and stops voting on
//!    that component until it succeeds again or its credential changes.
//! 2. **Tally.** Fresh, eligible probes vote by evidence class. The quorum rule
//!    is the Go aggregator's (`ceil(2/3·n)`, min 2); in addition, when an
//!    error-page signature shows up, only probes able to see signatures decide
//!    — v1 probes cannot see a broken page served with HTTP 200.
//! 3. **Hysteresis.** An incident opens after the bad tally holds for
//!    [`Params::open_after`] evaluations, resolves only after a healthy tally
//!    holds for [`Params::resolve_after`], and a relapse within
//!    [`Params::reopen_within`] reopens the same incident.
//! 4. **Latency.** Slowness is judged on the fleet's median latency, as a
//!    separate `slow` incident, never as per-probe votes.

use std::collections::{BTreeMap, BTreeSet};

use bgs_proto::Status;
use serde::{Deserialize, Serialize};

use crate::evidence::{Class, Evidence};
use crate::quorum;
use crate::target::{ComponentKey, EXCLUDED_REGION};

/// Tunables. [`Params::default`] is what production runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Params {
    /// A probe's latest observation stops counting after this many seconds.
    pub stale_after: i64,
    /// Consecutive bad evaluations before an incident opens.
    pub open_after: u32,
    /// Seconds a healthy tally must hold before an incident resolves.
    pub resolve_after: i64,
    /// A relapse this soon after resolution reopens the same incident.
    pub reopen_within: i64,
    /// Median latency above this is slow.
    pub slow_ms: i64,
    /// Seconds the median must stay above (or below) `slow_ms` to open (or
    /// resolve) a slow incident.
    pub slow_after: i64,
    /// Refusals, while the fleet is healthy, before a credential is invalid.
    pub cred_invalid_after: u32,
    /// A credential refusal only votes if that probe's credential worked this
    /// recently; otherwise the probe abstains.
    pub cred_recent: i64,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            stale_after: 180,
            open_after: 2,
            resolve_after: 180,
            reopen_within: 600,
            slow_ms: 5_000,
            slow_after: 180,
            cred_invalid_after: 3,
            cred_recent: 1_800,
        }
    }
}

/// Whether a probe's votes count at all. Comes from the probe registry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    #[default]
    Active,
    /// New probe: observations are recorded but do not vote yet.
    Probation,
    Disabled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredState {
    #[default]
    Unknown,
    Valid,
    Invalid,
}

/// One probe's credential, as seen on one component.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CredHealth {
    pub state: CredState,
    /// Consecutive refusals while the rest of the fleet was healthy.
    pub refusals: u32,
    pub last_ok: Option<i64>,
    pub fp: Option<String>,
    /// Newest observation already accounted for.
    seen_ts: i64,
    /// An invalid notice went out and no recovery notice since.
    notified: bool,
}

impl CredHealth {
    fn recently_ok(&self, now: i64, p: &Params) -> bool {
        self.last_ok.is_some_and(|t| now - t <= p.cred_recent)
    }
}

/// The instantaneous verdict of one evaluation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tally {
    /// `none` covers both "not enough conclusive probes" and "conclusive
    /// probes disagree"; `contested` tells the second apart.
    pub status: Status,
    /// Enough conclusive votes, but neither side reached a quorum: the normal
    /// state for a few ticks while staggered probes change their minds.
    #[serde(default)]
    pub contested: bool,
    /// Eligible fresh probes, abstentions included.
    pub active: u32,
    pub ok: u32,
    /// Failing votes of any class.
    pub bad: u32,
    /// Failing votes that count toward `down`.
    pub down: u32,
    /// Dominant failure, e.g. `network` or `signature:chobits_mysql`.
    pub cause: Option<String>,
    pub median_latency_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncidentType {
    #[default]
    Availability,
    Slow,
}

impl IncidentType {
    pub fn as_str(self) -> &'static str {
        match self {
            IncidentType::Availability => "availability",
            IncidentType::Slow => "slow",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Incident {
    pub r#type: IncidentType,
    /// Identity within a component, together with `type`.
    pub start_ts: i64,
    /// Set once resolved: the moment the component became healthy again.
    pub end_ts: Option<i64>,
    /// The last evaluation at which the failure still held.
    pub last_bad_ts: i64,
    /// Worst severity seen.
    pub status: Status,
    /// Severity right now.
    pub current: Status,
    pub peak_down: u32,
    pub peak_total: u32,
    pub reason: String,
}

impl Incident {
    pub fn duration(&self, now: i64) -> i64 {
        (self.end_ts.unwrap_or(now) - self.start_ts).max(60)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Opened,
    /// Severity rose within an open incident.
    Escalated,
    /// Severity fell within an open incident (still failing).
    Deescalated,
    Resolved,
    /// A resolved incident relapsed within `reopen_within`.
    Reopened,
    /// Not enough conclusive probes to say anything.
    CoverageLost,
    CoverageRestored,
    CredentialInvalid {
        probe: String,
    },
    CredentialRestored {
        probe: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub ts: i64,
    pub key: ComponentKey,
    pub kind: EventKind,
    /// The incident after the transition, for incident events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incident: Option<Incident>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
enum Phase {
    #[default]
    Operational,
    /// The bad tally held for `count` evaluations, starting at `since`.
    Suspect {
        since: i64,
        count: u32,
    },
    Open {
        inc: Incident,
    },
    /// Healthy since `healthy_since`; resolves after `resolve_after`.
    Recovering {
        inc: Incident,
        healthy_since: i64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Healthy,
    Failing,
    Contested,
    NoData,
}

/// How long the tally must lack conclusive data before coverage counts as lost.
const COVERAGE_GRACE: i64 = 60;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
enum SlowPhase {
    #[default]
    Normal,
    Over {
        since: i64,
    },
    Open {
        inc: Incident,
        under_since: Option<i64>,
    },
}

/// What the status page shows for a component right now.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct View {
    pub status: Status,
    /// Start of the unresolved incident, if any.
    pub since: Option<i64>,
    /// The unresolved incident's severity, kept while coverage is lost or
    /// recovery is being confirmed.
    pub outage_status: Option<Status>,
    pub median_latency_ms: Option<i64>,
    pub tally: Tally,
}

/// The full state of one component. Serializable so the aggregator can
/// persist it and resume across restarts without a warm-up gap.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ComponentEngine {
    pub key: ComponentKey,
    votes: BTreeMap<String, Evidence>,
    creds: BTreeMap<String, CredHealth>,
    phase: Phase,
    last_resolved: Option<Incident>,
    slow: SlowPhase,
    /// Since when the tally has lacked conclusive data.
    no_data_since: Option<i64>,
    /// A coverage-lost event went out and no restore since.
    coverage_lost: bool,
    tally: Tally,
}

impl ComponentEngine {
    pub fn new(key: ComponentKey) -> Self {
        Self {
            key,
            votes: BTreeMap::new(),
            creds: BTreeMap::new(),
            phase: Phase::Operational,
            last_resolved: None,
            slow: SlowPhase::Normal,
            no_data_since: None,
            coverage_lost: false,
            tally: Tally::default(),
        }
    }

    /// Records a probe's observation. Older-than-latest observations are
    /// ignored, so feeding order across probes does not matter.
    pub fn observe(&mut self, ev: Evidence) {
        match self.votes.get(&ev.probe) {
            Some(cur) if cur.ts > ev.ts => {}
            _ => {
                self.votes.insert(ev.probe.clone(), ev);
            }
        }
    }

    /// Each probe's latest observation.
    pub fn votes(&self) -> impl Iterator<Item = &Evidence> {
        self.votes.values()
    }

    pub fn credential(&self, probe: &str) -> Option<&CredHealth> {
        self.creds.get(probe)
    }

    /// Forgets probes silent for longer than `older_than` seconds.
    pub fn prune(&mut self, now: i64, older_than: i64) {
        self.votes.retain(|_, v| now - v.ts <= older_than);
        let live: BTreeSet<_> = self.votes.keys().cloned().collect();
        self.creds.retain(|p, c| live.contains(p) || c.state == CredState::Invalid);
    }

    /// The open (or recovering) availability incident.
    pub fn open_incident(&self) -> Option<&Incident> {
        match &self.phase {
            Phase::Open { inc } | Phase::Recovering { inc, .. } => Some(inc),
            _ => None,
        }
    }

    pub fn open_slow_incident(&self) -> Option<&Incident> {
        match &self.slow {
            SlowPhase::Open { inc, .. } => Some(inc),
            _ => None,
        }
    }

    /// Why `probe`'s vote does not count right now, if it does not.
    pub fn excluded(&self, probe: &str, now: i64, standing: Standing, p: &Params) -> Option<&'static str> {
        let v = self.votes.get(probe)?;
        if v.region == EXCLUDED_REGION {
            return Some("region");
        }
        match standing {
            Standing::Probation => return Some("probation"),
            Standing::Disabled => return Some("disabled"),
            Standing::Active => {}
        }
        if now - v.ts > p.stale_after {
            return Some("stale");
        }
        let cred = self.creds.get(probe);
        if cred.is_some_and(|c| c.state == CredState::Invalid) {
            return Some("credential");
        }
        if v.class == Class::Credential && !cred.is_some_and(|c| c.recently_ok(now, p)) {
            return Some("credential");
        }
        None
    }

    /// The current display view, as of the last evaluation.
    pub fn view(&self) -> View {
        let no_data = self.verdict() == Verdict::NoData;
        let mut view = View {
            status: if no_data { Status::None } else { Status::Ok },
            median_latency_ms: self.tally.median_latency_ms,
            tally: self.tally.clone(),
            ..View::default()
        };
        match &self.phase {
            Phase::Operational | Phase::Suspect { .. } => {}
            Phase::Open { inc } => {
                if !no_data {
                    view.status = inc.current;
                }
                view.since = Some(inc.start_ts);
                view.outage_status = Some(inc.current);
            }
            Phase::Recovering { inc, .. } => {
                view.since = Some(inc.start_ts);
                view.outage_status = Some(inc.current);
            }
        }
        if let SlowPhase::Open { inc, .. } = &self.slow {
            if view.status != Status::None {
                view.status = view.status.worst(Status::Degraded);
            }
            view.since = Some(view.since.map_or(inc.start_ts, |s| s.min(inc.start_ts)));
            view.outage_status = Some(view.outage_status.unwrap_or(Status::Degraded));
        }
        view
    }

    /// Runs one evaluation at `now` and returns the resulting events.
    pub fn evaluate(&mut self, now: i64, standing: &dyn Fn(&str) -> Standing, p: &Params) -> Vec<Event> {
        let mut events = Vec::new();
        self.update_credentials(now, standing, p, &mut events);
        self.tally = self.tally(now, standing, p, None);
        self.step_availability(now, p, &mut events);
        self.step_slow(now, p, &mut events);
        self.step_coverage(now, &mut events);
        events
    }

    fn verdict(&self) -> Verdict {
        match self.tally.status {
            s if s.is_incident() => Verdict::Failing,
            Status::Ok => Verdict::Healthy,
            _ if self.tally.contested => Verdict::Contested,
            _ => Verdict::NoData,
        }
    }

    /// Coverage loss is announced only once it outlasts a minute, so the
    /// first ticks after a start and brief gaps stay quiet.
    fn step_coverage(&mut self, now: i64, events: &mut Vec<Event>) {
        if self.verdict() == Verdict::NoData {
            let since = *self.no_data_since.get_or_insert(now);
            if !self.coverage_lost && now - since >= COVERAGE_GRACE {
                self.coverage_lost = true;
                events.push(self.event(since, EventKind::CoverageLost, None));
            }
        } else {
            self.no_data_since = None;
            if std::mem::take(&mut self.coverage_lost) {
                events.push(self.event(now, EventKind::CoverageRestored, None));
            }
        }
    }

    fn event(&self, ts: i64, kind: EventKind, incident: Option<Incident>) -> Event {
        Event { ts, key: self.key.clone(), kind, incident }
    }

    fn update_credentials(
        &mut self,
        now: i64,
        standing: &dyn Fn(&str) -> Standing,
        p: &Params,
        events: &mut Vec<Event>,
    ) {
        let fresh: Vec<Evidence> = self
            .votes
            .values()
            .filter(|v| self.creds.get(&v.probe).is_none_or(|c| v.ts > c.seen_ts))
            .cloned()
            .collect();
        for v in fresh {
            // Only ask the rest of the fleet when it matters.
            let fleet_ok =
                v.class == Class::Credential && self.tally(now, standing, p, Some(&v.probe)).status == Status::Ok;
            let cred = self.creds.entry(v.probe.clone()).or_default();
            cred.seen_ts = v.ts;
            if v.cred_fp.is_some() && v.cred_fp != cred.fp {
                if cred.fp.is_some() {
                    // A replaced credential starts over.
                    cred.state = CredState::Unknown;
                    cred.refusals = 0;
                }
                cred.fp.clone_from(&v.cred_fp);
            }
            match v.class {
                Class::Ok => {
                    cred.state = CredState::Valid;
                    cred.refusals = 0;
                    cred.last_ok = Some(v.ts);
                    if std::mem::take(&mut cred.notified) {
                        events.push(Event {
                            ts: now,
                            key: self.key.clone(),
                            kind: EventKind::CredentialRestored { probe: v.probe.clone() },
                            incident: None,
                        });
                    }
                }
                Class::Credential if fleet_ok => {
                    cred.refusals += 1;
                    if cred.refusals >= p.cred_invalid_after && cred.state != CredState::Invalid {
                        cred.state = CredState::Invalid;
                        cred.notified = true;
                        events.push(Event {
                            ts: now,
                            key: self.key.clone(),
                            kind: EventKind::CredentialInvalid { probe: v.probe.clone() },
                            incident: None,
                        });
                    }
                }
                // Refused while others fail too, or a failure that says
                // nothing about the credential.
                _ => {}
            }
        }
    }

    /// Tallies fresh eligible votes, optionally leaving one probe out.
    pub fn tally(&self, now: i64, standing: &dyn Fn(&str) -> Standing, p: &Params, skip: Option<&str>) -> Tally {
        let mut t = Tally::default();
        let mut latencies = Vec::new();
        let mut causes: BTreeMap<String, u32> = BTreeMap::new();
        // Signature-capable subset.
        let (mut cap_ok, mut cap_bad, mut cap_down) = (0u32, 0u32, 0u32);
        let mut sig_hits = 0u32;
        let mut sig_regions = BTreeSet::new();

        for (probe, v) in &self.votes {
            if skip == Some(probe.as_str())
                || now - v.ts > p.stale_after
                || v.region == EXCLUDED_REGION
                || standing(probe) != Standing::Active
            {
                continue;
            }
            let cred = self.creds.get(probe);
            if cred.is_some_and(|c| c.state == CredState::Invalid) {
                continue;
            }
            t.active += 1;
            let class = match v.class {
                Class::Credential if !cred.is_some_and(|c| c.recently_ok(now, p)) => Class::Abstain,
                c => c,
            };
            match class {
                Class::Abstain => {}
                Class::Ok => {
                    t.ok += 1;
                    latencies.push(v.latency_ms);
                    cap_ok += u32::from(v.capable);
                }
                c => {
                    t.bad += 1;
                    t.down += u32::from(c.is_down());
                    let cause = match (&v.signature, c) {
                        (Some(sig), Class::Signature) => format!("signature:{sig}"),
                        _ => c.as_str().to_string(),
                    };
                    *causes.entry(cause).or_default() += 1;
                    if v.capable || c == Class::Signature {
                        cap_bad += 1;
                        cap_down += u32::from(c.is_down());
                    }
                    if c == Class::Signature {
                        sig_hits += 1;
                        sig_regions.insert(v.region.clone());
                    }
                }
            }
        }

        let q = quorum(t.ok + t.bad);
        t.status = if t.down >= q {
            Status::Down
        } else if t.bad >= q {
            Status::Degraded
        } else if t.ok >= quorum(t.active) {
            Status::Ok
        } else {
            t.contested = t.ok + t.bad >= quorum(t.active);
            Status::None
        };
        // A broken page served with HTTP 200 looks healthy to probes that cannot
        // read bodies. Let the probes that can see it decide.
        if sig_hits > 0 {
            let qc = quorum(cap_ok + cap_bad);
            let capable = if cap_down >= qc {
                Status::Down
            } else if cap_bad >= qc || (sig_hits >= 2 && sig_regions.len() >= 2) {
                Status::Degraded
            } else {
                Status::Ok
            };
            if capable.is_incident() {
                t.status = t.status.worst(capable);
                t.contested = false;
            }
        }
        if t.status.is_incident() {
            t.cause = causes.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0))).map(|(c, _)| c);
        }
        if latencies.len() >= 2 {
            latencies.sort_unstable();
            let mid = latencies.len() / 2;
            t.median_latency_ms =
                Some(if latencies.len() % 2 == 0 { (latencies[mid - 1] + latencies[mid]) / 2 } else { latencies[mid] });
        }
        t
    }

    fn step_availability(&mut self, now: i64, p: &Params, events: &mut Vec<Event>) {
        let verdict = self.verdict();
        let phase = std::mem::take(&mut self.phase);
        self.phase = match (phase, verdict) {
            (Phase::Operational, Verdict::Failing) => self.suspect_or_open(now, now, 1, p, events),
            (Phase::Operational, _) => Phase::Operational,
            (Phase::Suspect { since, count }, Verdict::Failing) => {
                self.suspect_or_open(since, now, count + 1, p, events)
            }
            (Phase::Suspect { since, count }, Verdict::Contested) => Phase::Suspect { since, count },
            (Phase::Suspect { .. }, _) => Phase::Operational,
            (Phase::Open { mut inc } | Phase::Recovering { mut inc, .. }, Verdict::Failing) => {
                self.worsen(&mut inc, now, events);
                Phase::Open { inc }
            }
            // Nothing but a healthy quorum resolves an incident; anything else
            // interrupts recovery.
            (Phase::Open { inc } | Phase::Recovering { inc, .. }, Verdict::Contested | Verdict::NoData) => {
                Phase::Open { inc }
            }
            (Phase::Open { inc }, Verdict::Healthy) => Phase::Recovering { inc, healthy_since: now },
            (Phase::Recovering { mut inc, healthy_since }, Verdict::Healthy) => {
                if now - healthy_since >= p.resolve_after {
                    inc.end_ts = Some(healthy_since);
                    events.push(self.event(now, EventKind::Resolved, Some(inc.clone())));
                    self.last_resolved = Some(inc);
                    Phase::Operational
                } else {
                    Phase::Recovering { inc, healthy_since }
                }
            }
        };
    }

    fn suspect_or_open(&mut self, since: i64, now: i64, count: u32, p: &Params, events: &mut Vec<Event>) -> Phase {
        if count < p.open_after {
            return Phase::Suspect { since, count };
        }
        let status = self.tally.status;
        let inc = match self.last_resolved.take() {
            Some(mut prev) if prev.end_ts.is_some_and(|end| since - end <= p.reopen_within) => {
                prev.end_ts = None;
                prev.current = status;
                prev.status = prev.status.worst(status);
                prev.last_bad_ts = now;
                self.bump_peak(&mut prev);
                events.push(self.event(now, EventKind::Reopened, Some(prev.clone())));
                prev
            }
            _ => {
                let inc = Incident {
                    r#type: IncidentType::Availability,
                    start_ts: since,
                    end_ts: None,
                    last_bad_ts: now,
                    status,
                    current: status,
                    peak_down: self.tally.bad,
                    peak_total: self.tally.active,
                    reason: self.tally.cause.clone().unwrap_or_default(),
                };
                events.push(self.event(now, EventKind::Opened, Some(inc.clone())));
                inc
            }
        };
        Phase::Open { inc }
    }

    fn bump_peak(&self, inc: &mut Incident) {
        if self.tally.bad > inc.peak_down {
            inc.peak_down = self.tally.bad;
            inc.peak_total = self.tally.active;
        }
    }

    fn worsen(&self, inc: &mut Incident, now: i64, events: &mut Vec<Event>) {
        let status = self.tally.status;
        inc.last_bad_ts = now;
        inc.status = inc.status.worst(status);
        self.bump_peak(inc);
        if status != inc.current {
            let kind = if status.rank() > inc.current.rank() { EventKind::Escalated } else { EventKind::Deescalated };
            inc.current = status;
            if let Some(cause) = &self.tally.cause {
                inc.reason.clone_from(cause);
            }
            events.push(self.event(now, kind, Some(inc.clone())));
        }
    }

    fn step_slow(&mut self, now: i64, p: &Params, events: &mut Vec<Event>) {
        // Slowness is moot while the component is failing outright.
        let failing = matches!(self.phase, Phase::Open { .. });
        let slow = !failing && self.tally.median_latency_ms.is_some_and(|m| m > p.slow_ms);
        let phase = std::mem::take(&mut self.slow);
        self.slow = match phase {
            SlowPhase::Normal if slow => SlowPhase::Over { since: now },
            SlowPhase::Normal => SlowPhase::Normal,
            SlowPhase::Over { since } if slow => {
                if now - since >= p.slow_after {
                    let inc = Incident {
                        r#type: IncidentType::Slow,
                        start_ts: since,
                        end_ts: None,
                        last_bad_ts: now,
                        status: Status::Degraded,
                        current: Status::Degraded,
                        peak_down: self.tally.ok,
                        peak_total: self.tally.active,
                        reason: format!("slow:{}ms", self.tally.median_latency_ms.unwrap_or_default()),
                    };
                    events.push(self.event(now, EventKind::Opened, Some(inc.clone())));
                    SlowPhase::Open { inc, under_since: None }
                } else {
                    SlowPhase::Over { since }
                }
            }
            SlowPhase::Over { .. } => SlowPhase::Normal,
            SlowPhase::Open { mut inc, .. } if slow => {
                inc.last_bad_ts = now;
                SlowPhase::Open { inc, under_since: None }
            }
            SlowPhase::Open { mut inc, under_since } => {
                let since = under_since.unwrap_or(now);
                if now - since >= p.slow_after {
                    inc.end_ts = Some(since);
                    events.push(self.event(now, EventKind::Resolved, Some(inc)));
                    SlowPhase::Normal
                } else {
                    SlowPhase::Open { inc, under_since: Some(since) }
                }
            }
        };
    }
}

/// Feeds time-ordered evidence through an engine on a simulated evaluation
/// clock, exactly as the live loop would have. Used by the replay tool and
/// the tests.
pub struct Replay<'a> {
    pub engine: ComponentEngine,
    pub events: Vec<Event>,
    next_tick: Option<i64>,
    tick: i64,
    standing: &'a dyn Fn(&str) -> Standing,
    params: &'a Params,
}

impl<'a> Replay<'a> {
    pub fn new(key: ComponentKey, tick: i64, standing: &'a dyn Fn(&str) -> Standing, params: &'a Params) -> Self {
        Self { engine: ComponentEngine::new(key), events: Vec::new(), next_tick: None, tick, standing, params }
    }

    /// Evaluates every tick up to and including `ts`.
    pub fn advance(&mut self, ts: i64) {
        let next = self.next_tick.get_or_insert(ts.div_euclid(self.tick) * self.tick + self.tick);
        while *next <= ts {
            let at = *next;
            *next += self.tick;
            let evs = self.engine.evaluate(at, self.standing, self.params);
            self.events.extend(evs);
        }
    }

    pub fn observe(&mut self, ev: Evidence) {
        self.advance(ev.ts - 1);
        self.engine.observe(ev);
    }
}

#[cfg(test)]
mod tests;
