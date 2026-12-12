//! Probe-facing endpoints.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use bgs_core::engine::Standing;
use bgs_core::evidence;
use bgs_core::region;
use bgs_core::target::{self, CAPTURE_ONLINE, ComponentKey};
use bgs_proto::v2::{Plan, Report, ReportAck};
use bgs_proto::{Kind, Status, v1};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::{App, internal, json, now, text};
use crate::auth::{Grant, bearer};
use crate::store::{CheckRow, ProbeMeta};

/// Default probe round interval and per-request timeout.
const INTERVAL_S: u32 = 60;
const TIMEOUT_MS: u32 = 15_000;

/// `POST /api/ingest`: the legacy protocol, wire-compatible with deployed Go
/// probes. Results arrive already classified by the probe; the aggregator
/// re-derives evidence from status and error text.
pub async fn v1(State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let grant = match app.auth.grant(bearer(&headers).unwrap_or_default()).await {
        Ok(Some(g)) => g,
        Ok(None) => return text(StatusCode::UNAUTHORIZED, "unauthorized"),
        Err(err) => return internal(err),
    };
    let mut p: v1::IngestPayload = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(err) => return text(StatusCode::BAD_REQUEST, format!("bad json: {err}")),
    };
    if p.probe.is_empty() {
        return text(StatusCode::BAD_REQUEST, "missing probe");
    }
    // Reject unknown regions so a misconfigured probe surfaces immediately.
    let Some(code) = region::normalize(&p.region) else {
        return text(StatusCode::BAD_REQUEST, "invalid region (must be ISO 3166-1 alpha-2 country code)");
    };
    p.region = code;
    if !grant.allows(&p.probe) {
        return text(StatusCode::UNAUTHORIZED, "unauthorized");
    }

    let now = now();
    let mut rows = Vec::with_capacity(p.results.len());
    let mut observed = Vec::with_capacity(p.results.len());
    for mut r in p.results {
        if r.probe.is_empty() {
            r.probe.clone_from(&p.probe);
        }
        if r.region.is_empty() {
            r.region.clone_from(&p.region);
        }
        if !r.valid(now) || !target::monitored(&r.domain, r.kind) {
            continue;
        }
        let ev = evidence::from_v1(&r);
        // The Go aggregator stored a missing sign-in marker as `none`; keep
        // writing it that way so it stays a valid rollback target.
        let marker_missing = r.kind == Kind::Auth && r.status == Status::Degraded && r.err == "marker missing";
        let status = if marker_missing { Status::None } else { r.status };
        rows.push(CheckRow {
            ts: r.ts,
            probe: r.probe.clone(),
            region: r.region.clone(),
            domain: r.domain.clone(),
            kind: r.kind,
            status,
            latency_ms: r.latency.clamp(0, i32::MAX as i64) as i32,
            http_code: (r.http_code != 0).then_some(r.http_code as i32),
            err: (!r.err.is_empty()).then(|| r.err.clone()),
            source: Some(1),
            evidence: Some(ev.class),
            signature: ev.signature.clone(),
            ttfb_ms: None,
            probe_version: None,
            cred_fp: None,
        });
        observed.push((ComponentKey::new(r.domain, r.kind), ev));
    }
    let meta = ProbeMeta { protocol: 1, version: None, build: None };
    let accepted = rows.len();
    if let Err(err) = accept(&app, &grant, &p.probe, &p.region, &meta, rows, observed, now).await {
        return internal(err);
    }
    if p.online_count > 0 {
        record_online(&app, if p.online_ts == 0 { now } else { p.online_ts }, p.online_count).await;
    }
    json("", &serde_json::json!({ "ok": true, "accepted": accepted }))
}

/// `POST /api/v2/probe/report`: raw facts, classified here.
pub async fn v2(State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let grant = match app.auth.grant(bearer(&headers).unwrap_or_default()).await {
        Ok(Some(g)) => g,
        Ok(None) => return text(StatusCode::UNAUTHORIZED, "unauthorized"),
        Err(err) => return internal(err),
    };
    let r: Report = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(err) => return text(StatusCode::BAD_REQUEST, format!("bad json: {err}")),
    };
    if !grant.allows(&r.probe) {
        return text(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let Some(region) = region::normalize(&r.region) else {
        return text(StatusCode::BAD_REQUEST, "invalid region (must be ISO 3166-1 alpha-2 country code)");
    };

    let now = now();
    let catalog = app.catalog.read().expect("catalog lock").clone();
    let mut rows = Vec::with_capacity(r.results.len());
    let mut observed = Vec::with_capacity(r.results.len());
    let mut online = None;
    for o in &r.results {
        let Some(t) = target::lookup(&o.domain, o.kind) else { continue };
        if o.ts < now - 3600 || o.ts > now + 300 {
            continue;
        }
        let ev = evidence::from_v2(&r.probe, &region, o, t, &catalog);
        if t.online
            && let Some(n) = o.captures.get(CAPTURE_ONLINE).and_then(|v| v.parse::<i64>().ok())
        {
            online = Some((o.ts, n));
        }
        rows.push(CheckRow {
            ts: o.ts,
            probe: r.probe.clone(),
            region: region.clone(),
            domain: o.domain.clone(),
            kind: o.kind,
            status: ev.class.display_status(),
            latency_ms: o.timing.total_ms.min(i32::MAX as u32) as i32,
            http_code: o.http.as_ref().map(|h| h.code.into()),
            err: ev.detail.clone(),
            source: Some(2),
            evidence: Some(ev.class),
            signature: ev.signature.clone(),
            ttfb_ms: o.timing.ttfb_ms.map(|v| v.min(i32::MAX as u32) as i32),
            probe_version: Some(r.version.clone()),
            cred_fp: o.cred_fp.clone(),
        });
        observed.push((ComponentKey::new(o.domain.clone(), o.kind), ev));
    }
    let meta = ProbeMeta {
        protocol: 2,
        version: Some(r.version.clone()),
        build: (!r.target.is_empty()).then(|| r.target.clone()),
    };
    let accepted = rows.len() as u32;
    if let Err(err) = accept(&app, &grant, &r.probe, &region, &meta, rows, observed, now).await {
        return internal(err);
    }
    if let Some((ts, n)) = online {
        record_online(&app, ts, n).await;
    }
    json("", &ReportAck { accepted, plan_rev: build_plan(&app).rev })
}

#[derive(Deserialize)]
pub struct PlanQuery {
    probe: Option<String>,
}

/// `GET /api/v2/probe/plan?probe=<id>`: what to check and how.
pub async fn plan(State(app): State<Arc<App>>, headers: HeaderMap, Query(q): Query<PlanQuery>) -> Response {
    let grant = match app.auth.grant(bearer(&headers).unwrap_or_default()).await {
        Ok(Some(g)) => g,
        Ok(None) => return text(StatusCode::UNAUTHORIZED, "unauthorized"),
        Err(err) => return internal(err),
    };
    let probe = match (&grant, q.probe) {
        (Grant::Probe(p), _) => p.clone(),
        (_, Some(p)) if grant.allows(&p) => p,
        _ => return text(StatusCode::BAD_REQUEST, "missing or unauthorized ?probe="),
    };
    let mut plan = build_plan(&app);
    // Only console-issued tokens name exactly one probe; shared legacy
    // secrets never receive an operator's OAuth token.
    if matches!(grant, Grant::Probe(_)) {
        plan.bearer = app.console.bearer_for(&app.store, &probe).await;
    }
    // Who the probe is: a probe holding only a console token learns its id
    // and the region chosen in the console from here. Like `bearer`, neither
    // is part of `rev`.
    plan.region = match app.store.probe_row(&probe).await {
        Ok(row) => row.map(|r| r.region),
        Err(err) => {
            tracing::warn!(probe, err = format!("{err:#}"), "plan: probe lookup");
            None
        }
    };
    plan.probe = Some(probe);
    json("no-store", &plan)
}

/// The plan every probe gets. `rev` hashes everything but the per-probe
/// bearer token, so it changes exactly when probes should refetch.
pub fn build_plan(app: &App) -> Plan {
    let (targets, signatures, captures) = app.catalog.read().expect("catalog lock").plan_targets(TIMEOUT_MS);
    let mut plan = Plan {
        rev: 0,
        interval_s: INTERVAL_S,
        targets,
        signatures,
        captures,
        latest: app.release.read().expect("release lock").clone(),
        bearer: None,
        probe: None,
        region: None,
    };
    let digest = Sha256::digest(serde_json::to_vec(&plan).unwrap_or_default());
    plan.rev = u64::from_be_bytes(digest[..8].try_into().expect("8 bytes")) >> 1;
    plan
}

/// Stores checks, refreshes the probe's heartbeat, feeds the engine and pokes
/// the snapshot refresher.
#[allow(clippy::too_many_arguments)]
async fn accept(
    app: &App,
    grant: &Grant,
    probe: &str,
    region: &str,
    meta: &ProbeMeta,
    rows: Vec<CheckRow>,
    observed: Vec<(ComponentKey, evidence::Evidence)>,
    now: i64,
) -> anyhow::Result<()> {
    app.store.insert_checks(&rows).await?;
    if let Grant::Probe(own) = grant {
        app.console.saw_token(own, now);
    }
    let first_standing = if grant.is_legacy() { Standing::Active } else { Standing::Probation };
    if let Err(err) = app.store.upsert_probe(probe, region, now, meta, first_standing).await {
        tracing::warn!(probe, %err, "upsert probe");
    }
    if !observed.is_empty() {
        app.monitor.observe(observed);
        app.refresh.notify_one();
    }
    Ok(())
}

/// Every probe reports the counter, but a row is written only when it
/// changes: the site caches it for ~10 minutes upstream.
async fn record_online(app: &App, ts: i64, count: i64) {
    let count = count.clamp(0, i32::MAX as i64) as i32;
    {
        let mut last = app.last_online.lock().expect("online lock");
        if *last == count {
            return;
        }
        *last = count;
    }
    if let Err(err) = app.store.insert_online(ts, count).await {
        tracing::warn!(%err, "insert online count");
    }
}
