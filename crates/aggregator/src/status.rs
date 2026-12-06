//! Assembles the public status snapshot: the engine's live view, plus the
//! 30-day strip and 14-day incident list. Database-backed history is cached
//! for a few minutes; everything derived from it is recomputed on every
//! snapshot, so an ongoing incident's window is always current.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use bgs_core::target::{self, ComponentKey};
use bgs_core::uptime::{self, BadMinute, Window};
use bgs_proto::api::{ComponentStatus, Incident, Overall};
use bgs_proto::{Kind, Status};
use tokio::sync::{Mutex, watch};

use crate::monitor::Monitor;
use crate::store::{IncidentRow, Series, Store};

const STRIP_DAYS: u32 = 30;
const INCIDENT_DAYS: i64 = 14;
/// The most important knob for database load: the strip and archive barely
/// move between refreshes.
const HISTORY_TTL: Duration = Duration::from_secs(300);

#[derive(Default)]
struct History {
    /// Conclusive checks per CST day.
    totals: HashMap<ComponentKey, BTreeMap<i64, i64>>,
    /// Failed checks per minute, oldest first.
    bad: HashMap<ComponentKey, Vec<BadMinute>>,
    incidents: HashMap<ComponentKey, Vec<IncidentRow>>,
}

pub struct StatusService {
    store: Store,
    monitor: Arc<Monitor>,
    cache_path: Option<PathBuf>,
    history: Mutex<Option<(Instant, Arc<History>)>>,
    current: watch::Sender<Option<Arc<Overall>>>,
}

impl StatusService {
    pub fn new(store: Store, monitor: Arc<Monitor>, cache_path: Option<PathBuf>) -> Arc<Self> {
        let initial = cache_path.as_deref().and_then(load_cache);
        if initial.is_some() {
            tracing::info!(path = ?cache_path, "serving the cached snapshot until the first refresh");
        }
        let (current, _) = watch::channel(initial.map(Arc::new));
        Arc::new(Self { store, monitor, cache_path, history: Mutex::new(None), current })
    }

    /// The latest snapshot, if any.
    pub fn get(&self) -> Option<Arc<Overall>> {
        self.current.borrow().clone()
    }

    /// Fires whenever a new snapshot is published.
    pub fn watch(&self) -> watch::Receiver<Option<Arc<Overall>>> {
        self.current.subscribe()
    }

    /// Forces the next refresh to reload history from the database.
    pub async fn invalidate_history(&self) {
        *self.history.lock().await = None;
    }

    /// Recomputes and publishes the snapshot.
    pub async fn refresh(&self, now: i64) -> Result<Arc<Overall>> {
        let history = self.history().await?;
        let probes = self.store.list_probes(now).await?;
        let online = self.store.points(Series::Online, now - 86_400, 0).await?;
        let mut out = Overall {
            status: Status::None,
            message: String::new(),
            updated_at: now,
            components: Vec::with_capacity(target::ALL.len()),
            probes,
            online,
        };
        for live in self.monitor.live(now) {
            let t = target::lookup(&live.key.domain, live.key.kind).expect("live components are monitored");
            let stored = history.incidents.get(&live.key).map(Vec::as_slice).unwrap_or_default();
            // The engine is authoritative for what is still open.
            let mut rows: Vec<IncidentRow> = stored
                .iter()
                .filter(|r| !live.open.iter().any(|o| o.start_ts == r.start_ts))
                .map(|r| IncidentRow { ongoing: false, ..r.clone() })
                .collect();
            rows.extend(live.open.iter().map(|i| IncidentRow {
                domain: live.key.domain.clone(),
                kind: live.key.kind,
                start_ts: i.start_ts,
                end_ts: now,
                status: i.status,
                peak_down: i.peak_down as i32,
                peak_total: i.peak_total as i32,
                r#type: Some(i.r#type.as_str().into()),
                reason: Some(i.reason.clone()),
                ongoing: true,
            }));
            rows.sort_by_key(|r| r.start_ts);
            let windows: Vec<Window> = rows
                .iter()
                .map(|r| Window { start: r.start_ts, end: if r.ongoing { now } else { r.end_ts }, status: r.status })
                .collect();
            let counts = uptime::day_counts(
                history.totals.get(&live.key).unwrap_or(&BTreeMap::new()),
                history.bad.get(&live.key).map(Vec::as_slice).unwrap_or_default(),
                &windows,
            );
            let (days, uptime) = uptime::strip(STRIP_DAYS, now, &windows, &counts);
            let incidents: Vec<Incident> = rows
                .iter()
                .filter(|r| r.ongoing || r.end_ts >= now - INCIDENT_DAYS * 86_400)
                .map(|r| r.to_api(now))
                .collect();
            out.components.push(ComponentStatus {
                domain: t.domain.into(),
                kind: t.kind,
                label: t.label.into(),
                status: live.view.status,
                uptime,
                since: live.view.since,
                outage_status: live.view.outage_status,
                days,
                last_check: live.last_check,
                probe_views: live.probe_views,
                incidents,
                median_latency_ms: live.view.median_latency_ms,
            });
        }
        summarize(&mut out);
        let out = Arc::new(out);
        self.current.send_replace(Some(out.clone()));
        if let Some(path) = &self.cache_path {
            save_cache(path, &out);
        }
        Ok(out)
    }

    async fn history(&self) -> Result<Arc<History>> {
        let mut guard = self.history.lock().await;
        if let Some((at, h)) = guard.as_ref()
            && at.elapsed() < HISTORY_TTL
        {
            return Ok(h.clone());
        }
        let now = jiff::Timestamp::now().as_second();
        let since = bgs_core::cst::day_start(now) - (STRIP_DAYS as i64 - 1) * 86_400;
        let mut h = History::default();
        for r in self.store.day_totals(since).await? {
            let Some(kind) = Kind::parse(&r.kind) else { continue };
            h.totals.entry(ComponentKey::new(r.domain, kind)).or_default().insert(r.day_start, r.total);
        }
        for r in self.store.bad_minutes(since).await? {
            let Some(kind) = Kind::parse(&r.kind) else { continue };
            h.bad.entry(ComponentKey::new(r.domain, kind)).or_default().push(BadMinute {
                minute: r.minute,
                down: r.down,
                degrade: r.degrade,
            });
        }
        for r in self.store.incidents_since(since).await? {
            h.incidents.entry(ComponentKey::new(r.domain.clone(), r.kind)).or_default().push(r);
        }
        let h = Arc::new(h);
        *guard = Some((Instant::now(), h.clone()));
        Ok(h)
    }
}

/// The overall status is the worst component status; `none` with no
/// components at all.
pub fn summarize(out: &mut Overall) {
    out.status = if out.components.is_empty() {
        Status::None
    } else {
        out.components.iter().fold(Status::Ok, |acc, c| acc.worst(c.status))
    };
    out.message = out.status.message().to_string();
}

fn load_cache(path: &std::path::Path) -> Option<Overall> {
    let body = std::fs::read(path).ok()?;
    match serde_json::from_slice::<Overall>(&body) {
        Ok(mut o) => {
            o.components.retain(|c| target::monitored(&c.domain, c.kind));
            summarize(&mut o);
            Some(o)
        }
        Err(err) => {
            tracing::warn!(%err, "ignoring unreadable status cache");
            None
        }
    }
}

/// Persists the snapshot atomically (write + rename).
fn save_cache(path: &std::path::Path, o: &Overall) {
    let res = (|| -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec(o)?)?;
        std::fs::rename(tmp, path)
    })();
    if let Err(err) = res {
        tracing::warn!(%err, "status cache save");
    }
}
