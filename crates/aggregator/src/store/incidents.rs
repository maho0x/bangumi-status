use anyhow::Result;
use bgs_core::engine::{Event, EventKind, Incident, IncidentType};
use bgs_core::target::{self, ComponentKey};
use bgs_proto::api::{self, HistoryIncident};
use bgs_proto::{Kind, Status};

use super::Store;

/// An archived incident window, from either source.
#[derive(Clone, Debug, PartialEq)]
pub struct IncidentRow {
    pub domain: String,
    pub kind: Kind,
    pub start_ts: i64,
    pub end_ts: i64,
    pub status: Status,
    pub peak_down: i32,
    pub peak_total: i32,
    pub r#type: Option<String>,
    pub reason: Option<String>,
    /// Engine incidents still open.
    pub ongoing: bool,
}

impl IncidentRow {
    pub fn to_api(&self, now: i64) -> api::Incident {
        let end = if self.ongoing { now } else { self.end_ts };
        api::Incident {
            start_ts: self.start_ts,
            end_ts: end,
            status: self.status,
            duration_s: (end - self.start_ts).max(60),
            peak_down: self.peak_down.into(),
            peak_total: self.peak_total.into(),
            r#type: self.r#type.clone(),
            reason: self.reason.clone().filter(|r| !r.is_empty()),
            ongoing: self.ongoing,
        }
    }
}

impl Store {
    /// Writes an engine incident's current state. The `(domain, kind,
    /// start_ts)` key is shared with Go-walked rows; an engine row replaces a
    /// walked one with the same start.
    pub async fn upsert_incident(&self, key: &ComponentKey, inc: &Incident) -> Result<()> {
        let end = inc.end_ts.unwrap_or(inc.last_bad_ts).max(inc.start_ts);
        sqlx::query!(
            r#"
INSERT INTO incidents (domain, kind, start_ts, end_ts, status, peak_down, peak_total, type, reason, resolved_ts, source)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'engine')
ON CONFLICT (domain, kind, start_ts) DO UPDATE SET
  end_ts = EXCLUDED.end_ts, status = EXCLUDED.status, peak_down = EXCLUDED.peak_down,
  peak_total = EXCLUDED.peak_total, type = EXCLUDED.type, reason = EXCLUDED.reason,
  resolved_ts = EXCLUDED.resolved_ts, source = 'engine'
WHERE incidents.source <> 'engine' OR incidents.type IS NOT DISTINCT FROM EXCLUDED.type"#,
            key.domain,
            key.kind.as_str(),
            inc.start_ts,
            end,
            inc.status.as_str(),
            inc.peak_down as i32,
            inc.peak_total as i32,
            inc.r#type.as_str(),
            inc.reason,
            inc.end_ts,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Engine incidents the database still thinks are open.
    pub async fn open_incidents(&self) -> Result<Vec<(ComponentKey, i64, IncidentType)>> {
        let rows = sqlx::query!(
            r#"SELECT domain, kind, start_ts, type FROM incidents WHERE resolved_ts IS NULL AND source = 'engine'"#
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let ty = match r.r#type.as_deref() {
                    Some("slow") => IncidentType::Slow,
                    _ => IncidentType::Availability,
                };
                Some((ComponentKey::new(r.domain, Kind::parse(&r.kind)?), r.start_ts, ty))
            })
            .collect())
    }

    /// Marks an engine incident resolved at `end` without other changes, for
    /// rows whose engine state was lost.
    pub async fn close_incident(&self, key: &ComponentKey, start_ts: i64, end: i64) -> Result<()> {
        sqlx::query!(
            r#"UPDATE incidents SET resolved_ts = GREATEST($4, start_ts), end_ts = GREATEST($4, start_ts)
               WHERE domain = $1 AND kind = $2 AND start_ts = $3 AND resolved_ts IS NULL"#,
            key.domain,
            key.kind.as_str(),
            start_ts,
            end
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Every window overlapping `[since, ∞)`, oldest first.
    pub async fn incidents_since(&self, since: i64) -> Result<Vec<IncidentRow>> {
        let rows = sqlx::query!(
            r#"
SELECT domain, kind, start_ts, end_ts, status, peak_down, peak_total, type, reason,
       (resolved_ts IS NULL AND source = 'engine') AS "ongoing!"
FROM incidents WHERE end_ts >= $1 OR (resolved_ts IS NULL AND source = 'engine')
ORDER BY start_ts"#,
            since
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                Some(IncidentRow {
                    kind: Kind::parse(&r.kind)?,
                    domain: r.domain,
                    start_ts: r.start_ts,
                    end_ts: r.end_ts,
                    status: Status::parse(&r.status).unwrap_or(Status::Degraded),
                    peak_down: r.peak_down,
                    peak_total: r.peak_total,
                    r#type: r.r#type,
                    reason: r.reason,
                    ongoing: r.ongoing,
                })
            })
            .collect())
    }

    /// Every archived window starting in `[from, to)`, newest first.
    pub async fn list_incidents(&self, from: i64, to: i64, now: i64) -> Result<Vec<HistoryIncident>> {
        let rows = sqlx::query!(
            r#"
SELECT domain, kind, start_ts, end_ts, status, peak_down, peak_total, type, reason,
       (resolved_ts IS NULL AND source = 'engine') AS "ongoing!"
FROM incidents WHERE start_ts >= $1 AND start_ts < $2
ORDER BY start_ts DESC"#,
            from,
            to
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let kind = Kind::parse(&r.kind)?;
                let row = IncidentRow {
                    domain: r.domain.clone(),
                    kind,
                    start_ts: r.start_ts,
                    end_ts: r.end_ts,
                    status: Status::parse(&r.status).unwrap_or(Status::Degraded),
                    peak_down: r.peak_down,
                    peak_total: r.peak_total,
                    r#type: r.r#type,
                    reason: r.reason,
                    ongoing: r.ongoing,
                };
                Some(HistoryIncident {
                    incident: row.to_api(now),
                    label: target::label(&r.domain, kind),
                    domain: r.domain,
                    kind,
                })
            })
            .collect())
    }

    /// Start of the oldest archived window.
    pub async fn earliest_incident_ts(&self) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar!("SELECT MIN(start_ts) FROM incidents").fetch_one(&self.pool).await?)
    }

    /// Appends engine transitions to the event log and returns their ids.
    pub async fn insert_events(&self, events: &[Event]) -> Result<Vec<i64>> {
        let mut ids = Vec::with_capacity(events.len());
        let mut tx = self.pool.begin().await?;
        for e in events {
            let (name, probe) = event_name(&e.kind);
            let inc = e.incident.as_ref();
            let detail = serde_json::to_value(e)?;
            let id = sqlx::query_scalar!(
                r#"
INSERT INTO incident_events (ts, domain, kind, event, incident_type, incident_start_ts, status, probe, detail)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING id"#,
                e.ts,
                e.key.domain,
                e.key.kind.as_str(),
                name,
                inc.map(|i| i.r#type.as_str()),
                inc.map(|i| i.start_ts),
                inc.map(|i| i.current.as_str()),
                probe,
                detail
            )
            .fetch_one(&mut *tx)
            .await?;
            ids.push(id);
            match &e.kind {
                EventKind::CoverageLost => {
                    sqlx::query!(
                        "INSERT INTO coverage_gaps (domain, kind, start_ts) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
                        e.key.domain,
                        e.key.kind.as_str(),
                        e.ts
                    )
                    .execute(&mut *tx)
                    .await?;
                }
                EventKind::CoverageRestored => {
                    sqlx::query!(
                        "UPDATE coverage_gaps SET end_ts = $3 WHERE domain = $1 AND kind = $2 AND end_ts IS NULL",
                        e.key.domain,
                        e.key.kind.as_str(),
                        e.ts
                    )
                    .execute(&mut *tx)
                    .await?;
                }
                _ => {}
            }
        }
        tx.commit().await?;
        Ok(ids)
    }
}

pub fn event_name(k: &EventKind) -> (&'static str, Option<&str>) {
    match k {
        EventKind::Opened => ("opened", None),
        EventKind::Escalated => ("escalated", None),
        EventKind::Deescalated => ("deescalated", None),
        EventKind::Resolved => ("resolved", None),
        EventKind::Reopened => ("reopened", None),
        EventKind::CoverageLost => ("coverage_lost", None),
        EventKind::CoverageRestored => ("coverage_restored", None),
        EventKind::CredentialInvalid { probe } => ("credential_invalid", Some(probe)),
        EventKind::CredentialRestored { probe } => ("credential_restored", Some(probe)),
    }
}
