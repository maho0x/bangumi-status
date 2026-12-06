//! Daily rows scraped from chii.in/wiki/stats.

use anyhow::{Result, bail};
use bgs_proto::api::WikiStatsPoint;

use super::Store;

impl Store {
    /// Stores every scraped day and keeps the raw chart payload as an
    /// immutable snapshot. Returns how many rows it stored and the newest date.
    pub async fn upsert_wiki_stats(
        &self,
        points: &[WikiStatsPoint],
        chart_sets: &str,
        now: i64,
    ) -> Result<(usize, String)> {
        if points.is_empty() {
            return Ok((0, String::new()));
        }
        let mut latest = String::new();
        let mut tx = self.pool.begin().await?;
        for p in points {
            let Ok(day) = p.date.parse::<jiff::civil::Date>() else { bail!("invalid wiki stats date {:?}", p.date) };
            let raw = serde_json::to_value(p)?;
            let n = |v: i64| v as i32;
            sqlx::query!(
                r#"
INSERT INTO wiki_stats_daily (day, title, ts, register_total, collection_total, topic_total, reply_total,
  collection_1, collection_2, collection_3, collection_4, collection_5, topic_1, topic_2, topic_7,
  reply_1, reply_2, reply_3, reply_4, reply_5, reply_6, reply_7, reply_8, raw, updated_at)
VALUES ($1::text::date, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25)
ON CONFLICT (day) DO UPDATE SET title = EXCLUDED.title, ts = EXCLUDED.ts,
  register_total = EXCLUDED.register_total, collection_total = EXCLUDED.collection_total,
  topic_total = EXCLUDED.topic_total, reply_total = EXCLUDED.reply_total,
  collection_1 = EXCLUDED.collection_1, collection_2 = EXCLUDED.collection_2, collection_3 = EXCLUDED.collection_3,
  collection_4 = EXCLUDED.collection_4, collection_5 = EXCLUDED.collection_5,
  topic_1 = EXCLUDED.topic_1, topic_2 = EXCLUDED.topic_2, topic_7 = EXCLUDED.topic_7,
  reply_1 = EXCLUDED.reply_1, reply_2 = EXCLUDED.reply_2, reply_3 = EXCLUDED.reply_3, reply_4 = EXCLUDED.reply_4,
  reply_5 = EXCLUDED.reply_5, reply_6 = EXCLUDED.reply_6, reply_7 = EXCLUDED.reply_7, reply_8 = EXCLUDED.reply_8,
  raw = EXCLUDED.raw, updated_at = EXCLUDED.updated_at"#,
                day.to_string(),
                p.title,
                p.timestamp,
                n(p.register_total),
                n(p.collection_total),
                n(p.topic_total),
                n(p.reply_total),
                n(p.collection_1),
                n(p.collection_2),
                n(p.collection_3),
                n(p.collection_4),
                n(p.collection_5),
                n(p.topic_1),
                n(p.topic_2),
                n(p.topic_7),
                n(p.reply_1),
                n(p.reply_2),
                n(p.reply_3),
                n(p.reply_4),
                n(p.reply_5),
                n(p.reply_6),
                n(p.reply_7),
                n(p.reply_8),
                raw,
                now,
            )
            .execute(&mut *tx)
            .await?;
            latest = latest.max(p.date.clone());
        }
        if !chart_sets.is_empty() {
            let sets: serde_json::Value = serde_json::from_str(chart_sets)?;
            sqlx::query!(
                "INSERT INTO wiki_stats_snapshots (scraped_at, source_date, row_count, chart_sets) VALUES ($1, $2::text::date, $3, $4)",
                now,
                latest,
                points.len() as i32,
                sets
            )
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok((points.len(), latest))
    }

    /// Every stored day, oldest first, and when it was last scraped.
    pub async fn wiki_stats(&self) -> Result<(Vec<WikiStatsPoint>, i64)> {
        let rows = sqlx::query!(
            r#"
SELECT day::text AS "date!", title, ts, register_total, collection_total, topic_total, reply_total,
  collection_1, collection_2, collection_3, collection_4, collection_5, topic_1, topic_2, topic_7,
  reply_1, reply_2, reply_3, reply_4, reply_5, reply_6, reply_7, reply_8
FROM wiki_stats_daily ORDER BY day"#
        )
        .fetch_all(&self.pool)
        .await?;
        let points = rows
            .into_iter()
            .map(|r| WikiStatsPoint {
                title: r.title,
                date: r.date,
                timestamp: r.ts,
                register_total: r.register_total.into(),
                collection_total: r.collection_total.into(),
                topic_total: r.topic_total.into(),
                reply_total: r.reply_total.into(),
                collection_1: r.collection_1.into(),
                collection_2: r.collection_2.into(),
                collection_3: r.collection_3.into(),
                collection_4: r.collection_4.into(),
                collection_5: r.collection_5.into(),
                topic_1: r.topic_1.into(),
                topic_2: r.topic_2.into(),
                topic_7: r.topic_7.into(),
                reply_1: r.reply_1.into(),
                reply_2: r.reply_2.into(),
                reply_3: r.reply_3.into(),
                reply_4: r.reply_4.into(),
                reply_5: r.reply_5.into(),
                reply_6: r.reply_6.into(),
                reply_7: r.reply_7.into(),
                reply_8: r.reply_8.into(),
            })
            .collect();
        let scraped =
            sqlx::query_scalar!("SELECT MAX(scraped_at) FROM wiki_stats_snapshots").fetch_one(&self.pool).await?;
        Ok((points, scraped.unwrap_or(0)))
    }
}
