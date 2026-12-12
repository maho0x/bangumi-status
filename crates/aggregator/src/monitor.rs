//! Owns one [`ComponentEngine`] per monitored component. Ingest feeds it
//! evidence; a fixed 20 s clock evaluates it, persists what changed, and
//! publishes the resulting events. This is the only writer of engine
//! incidents.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, RwLock};

use anyhow::Result;
use bgs_core::engine::{ComponentEngine, CredState, Event, EventKind, Incident, Params, Replay, Standing};
use bgs_core::evidence::Evidence;
use bgs_core::target::{self, ComponentKey};
use bgs_proto::api::ProbeView;
use bgs_proto::v2::Credential;
use tokio::sync::broadcast;

use crate::store::Store;

/// The evaluation clock. The engine's debounce (`open_after` evaluations) is
/// defined against it, so it never speeds up with ingest.
pub const TICK_S: i64 = 20;
/// A persisted engine older than this is rebuilt from raw checks instead.
const STATE_FRESH_FOR: i64 = 600;
/// How much raw history a rebuild replays.
const WARMUP_S: i64 = 3600;
/// Probes silent this long are forgotten by the engine.
const FORGET_AFTER: i64 = 86_400;
/// Probe views older than this are not listed (as in Go).
const VIEW_WITHIN: i64 = 1800;

/// An engine event after it was stored.
#[derive(Clone, Debug)]
pub struct StoredEvent {
    pub id: i64,
    pub event: Event,
}

/// What the status page shows for one component right now.
#[derive(Clone, Debug)]
pub struct Live {
    pub key: ComponentKey,
    pub view: bgs_core::engine::View,
    pub probe_views: Vec<ProbeView>,
    pub last_check: i64,
    /// Open availability and slow incidents.
    pub open: Vec<Incident>,
}

pub struct Monitor {
    store: Store,
    params: Params,
    engines: Mutex<BTreeMap<ComponentKey, ComponentEngine>>,
    standings: RwLock<HashMap<String, Standing>>,
    events: broadcast::Sender<Arc<Vec<StoredEvent>>>,
}

impl Monitor {
    /// Restores persisted engines, rebuilding stale or missing ones from the
    /// last hour of raw checks (events produced while rebuilding are not
    /// announced), and reconciles incidents the database still holds open.
    pub async fn start(store: Store, params: Params, now: i64) -> Result<Arc<Self>> {
        let standings = store.standings().await?;
        let mut engines: BTreeMap<ComponentKey, ComponentEngine> = BTreeMap::new();
        for (engine, saved) in store.load_engines().await? {
            if now - saved <= STATE_FRESH_FOR && target::monitored(&engine.key.domain, engine.key.kind) {
                engines.insert(engine.key.clone(), engine);
            }
        }
        let missing: Vec<ComponentKey> =
            target::ALL.iter().map(|t| t.key()).filter(|k| !engines.contains_key(k)).collect();
        if !missing.is_empty() {
            let rows = store.checks_since(now - WARMUP_S).await?;
            let standing = |p: &str| standings.get(p).copied().unwrap_or_default();
            for key in missing {
                let mut replay = Replay::new(key.clone(), TICK_S, &standing, &params);
                for row in rows.iter().filter(|r| r.domain == key.domain && r.kind == key.kind) {
                    replay.observe(row.evidence());
                }
                replay.advance(now);
                tracing::info!(component = %key, open = replay.engine.open_incident().is_some(), "engine rebuilt from raw checks");
                engines.insert(key, replay.engine);
            }
        }
        // Anything the database holds open that no engine knows about lost its
        // state; close it where its record ends rather than leave it dangling.
        for (key, start, ty) in store.open_incidents().await? {
            let known = engines
                .get(&key)
                .into_iter()
                .flat_map(|e| [e.open_incident(), e.open_slow_incident()])
                .flatten()
                .any(|i| i.start_ts == start && i.r#type == ty);
            if !known {
                tracing::warn!(component = %key, start, "closing orphaned incident");
                store.close_incident(&key, start, now).await?;
            }
        }
        for e in engines.values() {
            for inc in [e.open_incident(), e.open_slow_incident()].into_iter().flatten() {
                store.upsert_incident(&e.key, inc).await?;
            }
        }
        let (events, _) = broadcast::channel(64);
        Ok(Arc::new(Self { store, params, engines: Mutex::new(engines), standings: RwLock::new(standings), events }))
    }

    pub fn params(&self) -> &Params {
        &self.params
    }

    /// Stored engine events, in order, after every tick that produced any.
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Vec<StoredEvent>>> {
        self.events.subscribe()
    }

    pub fn standing(&self, probe: &str) -> Standing {
        self.standings.read().expect("standings lock").get(probe).copied().unwrap_or_default()
    }

    pub fn set_standing(&self, probe: &str, standing: Standing) {
        self.standings.write().expect("standings lock").insert(probe.to_string(), standing);
    }

    pub async fn reload_standings(&self) -> Result<()> {
        let s = self.store.standings().await?;
        *self.standings.write().expect("standings lock") = s;
        Ok(())
    }

    /// Records evidence. Evaluation waits for the next tick.
    pub fn observe(&self, items: impl IntoIterator<Item = (ComponentKey, Evidence)>) {
        let mut engines = self.engines.lock().expect("engines lock");
        for (key, ev) in items {
            engines.entry(key.clone()).or_insert_with(|| ComponentEngine::new(key)).observe(ev);
        }
    }

    /// Evaluates every engine at `now`, persists incidents, events and state,
    /// and publishes the stored events.
    pub async fn tick(&self, now: i64) -> Result<Vec<StoredEvent>> {
        let standings = self.standings.read().expect("standings lock").clone();
        let standing = |p: &str| standings.get(p).copied().unwrap_or_default();
        let (events, snapshot) = {
            let mut engines = self.engines.lock().expect("engines lock");
            let mut events = Vec::new();
            for e in engines.values_mut() {
                e.prune(now, FORGET_AFTER);
                events.extend(e.evaluate(now, &standing, &self.params));
            }
            (events, engines.values().cloned().collect::<Vec<_>>())
        };

        // Incidents first, so the archive never lags the events about them.
        for ev in &events {
            if let Some(inc) = &ev.incident {
                self.store.upsert_incident(&ev.key, inc).await?;
            }
        }
        for e in &snapshot {
            for inc in [e.open_incident(), e.open_slow_incident()].into_iter().flatten() {
                self.store.upsert_incident(&e.key, inc).await?;
            }
        }
        let ids = self.store.insert_events(&events).await?;
        self.store.save_engines(&snapshot.iter().collect::<Vec<_>>(), now).await?;

        let stored: Vec<StoredEvent> =
            ids.into_iter().zip(events).map(|(id, event)| StoredEvent { id, event }).collect();
        for s in &stored {
            log_event(&s.event);
        }
        if !stored.is_empty() {
            let _ = self.events.send(Arc::new(stored.clone()));
        }
        Ok(stored)
    }

    /// Components on which the engine stopped trusting a probe's
    /// credential, so its votes there are set aside.
    pub fn probe_issues(&self, probe: &str) -> Vec<(String, &'static str, Credential)> {
        let engines = self.engines.lock().expect("engines lock");
        target::ALL
            .iter()
            .filter(|t| {
                engines.get(&t.key()).and_then(|e| e.credential(probe)).is_some_and(|c| c.state == CredState::Invalid)
            })
            .map(|t| (t.label.to_string(), "credential", t.credential))
            .collect()
    }

    /// Whether `probe` voted on a cookie-signed-in component (the main
    /// sites' signed-in checks) within `within` seconds. A probe without a
    /// cookie skips those targets entirely.
    pub fn signed_in(&self, probe: &str, now: i64, within: i64) -> bool {
        let engines = self.engines.lock().expect("engines lock");
        target::ALL
            .iter()
            .filter(|t| t.credential == Credential::Cookie)
            .any(|t| engines.get(&t.key()).is_some_and(|e| e.votes().any(|v| v.probe == probe && now - v.ts <= within)))
    }

    /// The live view of every monitored component, in UI order.
    pub fn live(&self, now: i64) -> Vec<Live> {
        let standings = self.standings.read().expect("standings lock").clone();
        let engines = self.engines.lock().expect("engines lock");
        target::ALL
            .iter()
            .map(|t| {
                let key = t.key();
                let Some(e) = engines.get(&key) else {
                    return Live {
                        key,
                        view: bgs_core::engine::View { status: bgs_proto::Status::None, ..Default::default() },
                        probe_views: vec![],
                        last_check: 0,
                        open: vec![],
                    };
                };
                let mut probe_views: Vec<ProbeView> = e
                    .votes()
                    .filter(|v| now - v.ts <= VIEW_WITHIN)
                    .map(|v| ProbeView {
                        probe: v.probe.clone(),
                        region: v.region.clone(),
                        status: v.class.display_status(),
                        latency_ms: v.latency_ms,
                        http_code: v.http_code,
                        ts: v.ts,
                        err: v.detail.clone(),
                        excluded: e
                            .excluded(&v.probe, now, standings.get(&v.probe).copied().unwrap_or_default(), &self.params)
                            .map(str::to_string),
                    })
                    .collect();
                probe_views.sort_by(|a, b| a.region.cmp(&b.region).then_with(|| a.probe.cmp(&b.probe)));
                let last_check = e.votes().map(|v| v.ts).max().unwrap_or(0);
                Live {
                    key,
                    view: e.view(),
                    probe_views,
                    last_check,
                    open: [e.open_incident(), e.open_slow_incident()].into_iter().flatten().cloned().collect(),
                }
            })
            .collect()
    }
}

fn log_event(e: &Event) {
    let inc = e.incident.as_ref();
    match &e.kind {
        EventKind::CredentialInvalid { probe } | EventKind::CredentialRestored { probe } => {
            tracing::info!(component = %e.key, event = ?e.kind, probe, "credential")
        }
        kind => tracing::info!(
            component = %e.key,
            event = ?kind,
            status = inc.map(|i| i.current.as_str()),
            r#type = inc.map(|i| i.r#type.as_str()),
            reason = inc.map(|i| i.reason.as_str()),
            "incident"
        ),
    }
}
