use anyhow::Result;
use bgs_core::engine::ComponentEngine;
use bgs_proto::Kind;

use super::Store;

impl Store {
    /// Persisted engine states with when each was saved.
    pub async fn load_engines(&self) -> Result<Vec<(ComponentEngine, i64)>> {
        let rows =
            sqlx::query!("SELECT domain, kind, state, updated_at FROM component_state").fetch_all(&self.pool).await?;
        let mut out = Vec::new();
        for r in rows {
            if Kind::parse(&r.kind).is_none() {
                continue;
            }
            match serde_json::from_value::<ComponentEngine>(r.state) {
                Ok(e) => out.push((e, r.updated_at)),
                Err(err) => {
                    tracing::warn!(domain = r.domain, kind = r.kind, %err, "discarding unreadable engine state")
                }
            }
        }
        Ok(out)
    }

    pub async fn save_engines(&self, engines: &[&ComponentEngine], now: i64) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        for e in engines {
            sqlx::query!(
                r#"INSERT INTO component_state (domain, kind, state, updated_at) VALUES ($1, $2, $3, $4)
                   ON CONFLICT (domain, kind) DO UPDATE SET state = EXCLUDED.state, updated_at = EXCLUDED.updated_at"#,
                e.key.domain,
                e.key.kind.as_str(),
                serde_json::to_value(e)?,
                now
            )
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
