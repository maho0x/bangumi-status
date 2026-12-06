use anyhow::Result;
use bgs_core::cst;
use bgs_core::evidence::{Class, Evidence};
use bgs_proto::{Kind, Status};

use super::Store;

/// One stored observation: the Go-compatible columns plus what the engine
/// classified.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckRow {
    pub ts: i64,
    pub probe: String,
    pub region: String,
    pub domain: String,
    pub kind: Kind,
    /// As reported by a v1 probe; the class's display status for v2.
    pub status: Status,
    pub latency_ms: i32,
    pub http_code: Option<i32>,
    pub err: Option<String>,
    /// 1 or 2; `None` for rows the Go aggregator wrote.
    pub source: Option<i16>,
    pub evidence: Option<Class>,
    pub signature: Option<String>,
    pub ttfb_ms: Option<i32>,
    pub probe_version: Option<String>,
    pub cred_fp: Option<String>,
}

impl CheckRow {
    /// Re-derives the evidence a stored row stands for. Rows the Go
    /// aggregator wrote carry no class and are classified as v1 results.
    pub fn evidence(&self) -> Evidence {
        let (class, signature) = match self.evidence {
            Some(c) => (c, self.signature.clone()),
            None => bgs_core::evidence::classify_v1(
                self.kind,
                self.status,
                self.http_code.unwrap_or(0).into(),
                self.err.as_deref().unwrap_or(""),
            ),
        };
        Evidence {
            ts: self.ts,
            probe: self.probe.clone(),
            region: self.region.clone(),
            class,
            latency_ms: self.ttfb_ms.unwrap_or(self.latency_ms).into(),
            http_code: self.http_code.map(Into::into),
            detail: self.err.clone(),
            signature,
            capable: self.source == Some(2),
            cred_fp: self.cred_fp.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DayTotalRow {
    pub domain: String,
    pub kind: String,
    pub day_start: i64,
    pub total: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadMinuteRow {
    pub domain: String,
    pub kind: String,
    pub minute: i64,
    pub down: i64,
    pub degrade: i64,
}

impl Store {
    /// Appends observations to the partitioned checks table.
    pub async fn insert_checks(&self, rows: &[CheckRow]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let col = |f: fn(&CheckRow) -> String| rows.iter().map(f).collect::<Vec<_>>();
        let ts: Vec<i64> = rows.iter().map(|r| r.ts).collect();
        let latency: Vec<i32> = rows.iter().map(|r| r.latency_ms).collect();
        let http: Vec<Option<i32>> = rows.iter().map(|r| r.http_code).collect();
        let err: Vec<Option<String>> = rows.iter().map(|r| r.err.clone()).collect();
        let source: Vec<Option<i16>> = rows.iter().map(|r| r.source).collect();
        let evidence: Vec<Option<String>> = rows.iter().map(|r| r.evidence.map(|c| c.as_str().to_string())).collect();
        let signature: Vec<Option<String>> = rows.iter().map(|r| r.signature.clone()).collect();
        let ttfb: Vec<Option<i32>> = rows.iter().map(|r| r.ttfb_ms).collect();
        let version: Vec<Option<String>> = rows.iter().map(|r| r.probe_version.clone()).collect();
        let fp: Vec<Option<String>> = rows.iter().map(|r| r.cred_fp.clone()).collect();
        sqlx::query!(
            r#"
INSERT INTO checks (ts, probe, region, domain, kind, status, latency_ms, http_code, err,
                    source, evidence, signature, ttfb_ms, probe_version, cred_fp)
SELECT * FROM UNNEST($1::bigint[], $2::text[], $3::text[], $4::text[], $5::text[], $6::text[], $7::int[],
                     $8::int[], $9::text[], $10::smallint[], $11::text[], $12::text[], $13::int[], $14::text[],
                     $15::text[])"#,
            &ts,
            &col(|r| r.probe.clone()),
            &col(|r| r.region.clone()),
            &col(|r| r.domain.clone()),
            &col(|r| r.kind.as_str().to_string()),
            &col(|r| r.status.as_str().to_string()),
            &latency,
            &http as &[Option<i32>],
            &err as &[Option<String>],
            &source as &[Option<i16>],
            &evidence as &[Option<String>],
            &signature as &[Option<String>],
            &ttfb as &[Option<i32>],
            &version as &[Option<String>],
            &fp as &[Option<String>],
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Every observation since `since`, oldest first: the engine's warm-up.
    pub async fn checks_since(&self, since: i64) -> Result<Vec<CheckRow>> {
        let rows = sqlx::query!(
            r#"
SELECT ts, probe, region, domain, kind, status, latency_ms, http_code, err,
       source, evidence, signature, ttfb_ms, probe_version, cred_fp
FROM checks WHERE ts >= $1 ORDER BY ts"#,
            since
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                Some(CheckRow {
                    ts: r.ts,
                    probe: r.probe,
                    region: r.region,
                    domain: r.domain,
                    kind: Kind::parse(&r.kind)?,
                    status: Status::parse(&r.status).unwrap_or(Status::None),
                    latency_ms: r.latency_ms,
                    http_code: r.http_code.filter(|c| *c != 0),
                    err: r.err.filter(|e| !e.is_empty()),
                    source: r.source,
                    evidence: r.evidence.as_deref().and_then(Class::parse),
                    signature: r.signature,
                    ttfb_ms: r.ttfb_ms,
                    probe_version: r.probe_version,
                    cred_fp: r.cred_fp,
                })
            })
            .collect())
    }

    /// Conclusive checks per component and CST day (`none` results are not
    /// counted, as in Go).
    pub async fn day_totals(&self, since: i64) -> Result<Vec<DayTotalRow>> {
        let rows = sqlx::query!(
            r#"
SELECT domain AS "domain!", kind AS "kind!",
       ((ts + 28800) / 86400) * 86400 - 28800 AS "day_start!",
       COUNT(*) AS "total!"
FROM checks
WHERE ts >= $1 AND region <> 'cn' AND status <> 'none'
GROUP BY 1, 2, 3"#,
            since
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| DayTotalRow { domain: r.domain, kind: r.kind, day_start: r.day_start, total: r.total })
            .collect())
    }

    /// Failed checks per component and minute. Only the ones inside incident
    /// windows are shown, so a lone failing probe never shows up on a day
    /// the component was up.
    pub async fn bad_minutes(&self, since: i64) -> Result<Vec<BadMinuteRow>> {
        let rows = sqlx::query!(
            r#"
SELECT domain AS "domain!", kind AS "kind!", (ts / 60) * 60 AS "minute!",
       COUNT(*) FILTER (WHERE status = 'down') AS "down!",
       COUNT(*) FILTER (WHERE status = 'degraded') AS "degrade!"
FROM checks
WHERE ts >= $1 AND region <> 'cn' AND status IN ('down', 'degraded')
GROUP BY 1, 2, 3"#,
            since
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| BadMinuteRow {
                domain: r.domain,
                kind: r.kind,
                minute: r.minute,
                down: r.down,
                degrade: r.degrade,
            })
            .collect())
    }

    /// Creates the daily checks partitions (UTC days) from yesterday through
    /// `days_ahead` days from `now`. Idempotent; inserts fail without one.
    pub async fn ensure_partitions(&self, now: i64, days_ahead: i64) -> Result<()> {
        let today = now.div_euclid(86_400) * 86_400;
        for i in -1..=days_ahead {
            let start = today + i * 86_400;
            let name = partition_name(start);
            // Identifiers cannot be bound; `name` is generated, never input.
            let sql = format!(
                r#"CREATE TABLE IF NOT EXISTS "{name}" PARTITION OF checks FOR VALUES FROM ({start}) TO ({})"#,
                start + 86_400
            );
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(&self.pool).await?;
        }
        Ok(())
    }

    /// Drops every daily partition ending at or before `cutoff`.
    pub async fn drop_partitions_before(&self, cutoff: i64) -> Result<usize> {
        let names = sqlx::query_scalar!(
            r#"SELECT c.relname AS "name!" FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
               WHERE i.inhparent = 'checks'::regclass"#
        )
        .fetch_all(&self.pool)
        .await?;
        let mut dropped = 0;
        for name in names {
            let Some(start) = partition_start(&name) else { continue };
            if start + 86_400 > cutoff {
                continue;
            }
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!(r#"DROP TABLE IF EXISTS "{name}""#))).execute(&self.pool).await?;
            dropped += 1;
        }
        Ok(dropped)
    }
}

/// `checks_YYYYMMDD` for the UTC day starting at `start`.
fn partition_name(start: i64) -> String {
    // Partitions are UTC days; shift the CST calendar back by its offset.
    let d = cst::date(start - cst::OFFSET_S);
    format!("checks_{:04}{:02}{:02}", d.year(), d.month(), d.day())
}

pub(super) fn partition_start(name: &str) -> Option<i64> {
    let digits = name.strip_prefix("checks_")?;
    if digits.len() != 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let date = jiff::civil::Date::new(digits[..4].parse().ok()?, digits[4..6].parse().ok()?, digits[6..].parse().ok()?)
        .ok()?;
    Some(cst::date_start(date) + cst::OFFSET_S)
}

#[cfg(test)]
mod tests {
    #[test]
    fn partition_names_round_trip() {
        let start = 1_796_515_200; // 2026-12-06 00:00 UTC
        assert_eq!(super::partition_name(start), "checks_20261206");
        assert_eq!(super::partition_start("checks_20261206"), Some(start));
        assert_eq!(super::partition_start("checks_default"), None);
    }
}
