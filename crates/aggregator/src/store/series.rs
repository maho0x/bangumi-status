use anyhow::Result;
use bgs_proto::api::OnlinePoint;

use super::Store;

/// A `(ts_min, value)` series.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Series {
    /// bangumi.tv's signed-in "online: N" badge. Its cache-rebuild artifacts
    /// (one reading ≈ old + new ≈ 2× the real count) are filtered on read.
    Online,
    /// Concurrent status-page viewers, per-minute peak.
    Traffic,
}

impl Store {
    /// Records an online-count sample at minute resolution. Callers write only
    /// when the value changes; the chart carries it forward in between.
    pub async fn insert_online(&self, ts: i64, count: i32) -> Result<()> {
        if ts <= 0 || count <= 0 {
            return Ok(());
        }
        sqlx::query!(
            "INSERT INTO online_counts (ts_min, count) VALUES ($1, $2)
             ON CONFLICT (ts_min) DO UPDATE SET count = EXCLUDED.count",
            ts - ts % 60,
            count
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn latest_online(&self) -> Result<i32> {
        Ok(sqlx::query_scalar!("SELECT count FROM online_counts ORDER BY ts_min DESC LIMIT 1")
            .fetch_optional(&self.pool)
            .await?
            .unwrap_or(0))
    }

    /// Folds a concurrent-viewer count into its minute's peak.
    pub async fn insert_traffic(&self, ts: i64, viewers: i32) -> Result<()> {
        if ts <= 0 || viewers < 0 {
            return Ok(());
        }
        sqlx::query!(
            "INSERT INTO traffic_samples (ts_min, viewers) VALUES ($1, $2)
             ON CONFLICT (ts_min) DO UPDATE SET viewers = GREATEST(traffic_samples.viewers, EXCLUDED.viewers)",
            ts - ts % 60,
            viewers
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The series since `since`, oldest first: raw minute samples when
    /// `bucket` is 0, otherwise per-bucket average with min/max as the band.
    pub async fn points(&self, series: Series, since: i64, bucket: i64) -> Result<Vec<OnlinePoint>> {
        // Isolated peaks above 1.5× both neighbours are cache-rebuild
        // artifacts; ramps and oscillation pass untouched.
        let rows = match (series, bucket) {
            (Series::Online, 0) => sqlx::query!(
                r#"
SELECT ts_min AS "ts!", count AS "count!", NULL::int AS low, NULL::int AS peak FROM (
  SELECT ts_min, count, LAG(count) OVER w AS prev, LEAD(count) OVER w AS next
  FROM online_counts WHERE ts_min >= $1 WINDOW w AS (ORDER BY ts_min)) z
WHERE prev IS NULL OR next IS NULL OR NOT (count::numeric > prev * 1.5 AND count::numeric > next * 1.5)
ORDER BY ts_min"#,
                since
            )
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(|r| (r.ts, r.count, r.low, r.peak))
            .collect::<Vec<_>>(),
            (Series::Online, b) => sqlx::query!(
                r#"
SELECT (ts_min / $2) * $2 AS "ts!", ROUND(AVG(count))::int AS "count!", MIN(count) AS low, MAX(count) AS peak FROM (
  SELECT ts_min, count, LAG(count) OVER w AS prev, LEAD(count) OVER w AS next
  FROM online_counts WHERE ts_min >= $1 WINDOW w AS (ORDER BY ts_min)) z
WHERE prev IS NULL OR next IS NULL OR NOT (count::numeric > prev * 1.5 AND count::numeric > next * 1.5)
GROUP BY 1 ORDER BY 1"#,
                since,
                b
            )
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(|r| (r.ts, r.count, r.low, r.peak))
            .collect(),
            (Series::Traffic, 0) => sqlx::query!(
                r#"SELECT ts_min AS "ts!", viewers AS "count!", NULL::int AS low, NULL::int AS peak
                   FROM traffic_samples WHERE ts_min >= $1 ORDER BY ts_min"#,
                since
            )
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(|r| (r.ts, r.count, r.low, r.peak))
            .collect(),
            (Series::Traffic, b) => sqlx::query!(
                r#"SELECT (ts_min / $2) * $2 AS "ts!", ROUND(AVG(viewers))::int AS "count!",
                          MIN(viewers) AS low, MAX(viewers) AS peak
                   FROM traffic_samples WHERE ts_min >= $1 GROUP BY 1 ORDER BY 1"#,
                since,
                b
            )
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(|r| (r.ts, r.count, r.low, r.peak))
            .collect(),
        };
        // Go wrote zero low/peak for raw series and the JSON omitted them.
        Ok(rows
            .into_iter()
            .map(|(ts, count, low, peak)| OnlinePoint {
                ts,
                count: count.into(),
                low: low.filter(|v| *v != 0).map(Into::into),
                peak: peak.filter(|v| *v != 0).map(Into::into),
            })
            .collect())
    }
}
