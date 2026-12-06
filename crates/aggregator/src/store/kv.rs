use anyhow::Result;

use super::Store;

impl Store {
    /// A small persisted key/value setting.
    pub async fn get_config(&self, key: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar!("SELECT value FROM config WHERE key = $1", key).fetch_optional(&self.pool).await?)
    }

    pub async fn set_config(&self, key: &str, value: &str) -> Result<()> {
        sqlx::query!(
            "INSERT INTO config (key, value) VALUES ($1, $2) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
            key,
            value
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Cheap figures for `/api/health`. Row counts come from planner
    /// statistics and never scan the partitioned table.
    pub async fn health(&self) -> Result<serde_json::Map<String, serde_json::Value>> {
        let mut out = serde_json::Map::new();
        let rows = sqlx::query_scalar!(
            r#"
WITH child_rels AS (SELECT inhrelid AS oid FROM pg_inherits WHERE inhparent = 'checks'::regclass),
rels AS (SELECT oid FROM child_rels UNION ALL SELECT 'checks'::regclass WHERE NOT EXISTS (SELECT 1 FROM child_rels))
SELECT COALESCE(SUM(GREATEST(c.reltuples, 0))::bigint, 0) AS "rows!" FROM rels r JOIN pg_class c ON c.oid = r.oid"#
        )
        .fetch_one(&self.pool)
        .await?;
        out.insert("check_rows".into(), rows.into());
        let first = sqlx::query_scalar!(
            r#"SELECT MIN(c.relname::text) FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
               WHERE i.inhparent = 'checks'::regclass AND c.relname ~ '^checks_[0-9]{8}$'"#
        )
        .fetch_one(&self.pool)
        .await?;
        if let Some(start) = first.as_deref().and_then(super::checks::partition_start) {
            out.insert("earliest".into(), start.into());
        }
        if let Some(latest) = self.latest_probe_seen().await? {
            out.insert("latest".into(), latest.into());
        }
        let days =
            sqlx::query_scalar!(r#"SELECT COUNT(*) AS "n!" FROM wiki_stats_daily"#).fetch_one(&self.pool).await?;
        out.insert("wiki_stats_days".into(), days.into());
        Ok(out)
    }
}
