use std::collections::HashMap;

use anyhow::Result;
use bgs_core::engine::Standing;
use bgs_proto::api;

use super::Store;

/// A probe listed for a day after it was last seen.
const LISTED_FOR: i64 = 86_400;
/// How recent a heartbeat must be to count as online.
const ONLINE_WITHIN: i64 = 180;

/// What a probe told us about itself on its latest report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProbeMeta {
    pub protocol: i16,
    pub version: Option<String>,
    pub build: Option<String>,
}

pub fn parse_standing(s: &str) -> Standing {
    match s {
        "probation" => Standing::Probation,
        "disabled" => Standing::Disabled,
        _ => Standing::Active,
    }
}

pub fn standing_str(s: Standing) -> &'static str {
    match s {
        Standing::Active => "active",
        Standing::Probation => "probation",
        Standing::Disabled => "disabled",
    }
}

impl Store {
    /// Registers a probe or refreshes its heartbeat. A newly seen probe gets
    /// `standing`; an existing one keeps its own.
    pub async fn upsert_probe(
        &self,
        name: &str,
        region: &str,
        now: i64,
        meta: &ProbeMeta,
        standing: Standing,
    ) -> Result<()> {
        sqlx::query!(
            r#"
INSERT INTO probes (name, region, last_seen, protocol, version, build, standing, created_at)
VALUES ($1, $2, $3, $4, $5, $6, $7, $3)
ON CONFLICT (name) DO UPDATE SET region = EXCLUDED.region, last_seen = EXCLUDED.last_seen,
  protocol = EXCLUDED.protocol, version = COALESCE(EXCLUDED.version, probes.version),
  build = COALESCE(EXCLUDED.build, probes.build)"#,
            name,
            region,
            now,
            meta.protocol,
            meta.version,
            meta.build,
            standing_str(standing),
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Probes seen within the last day, ordered by region then name.
    pub async fn list_probes(&self, now: i64) -> Result<Vec<api::Probe>> {
        let rows = sqlx::query!(
            r#"SELECT name, region, last_seen, protocol, version, standing FROM probes
               WHERE last_seen >= $1 ORDER BY region, name"#,
            now - LISTED_FOR
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| api::Probe {
                online: now - r.last_seen < ONLINE_WITHIN,
                name: r.name,
                region: r.region,
                last_seen: r.last_seen,
                protocol: r.protocol.map(Into::into),
                version: r.version,
                standing: (r.standing != "active").then_some(r.standing),
            })
            .collect())
    }

    /// Every probe's standing.
    pub async fn standings(&self) -> Result<HashMap<String, Standing>> {
        let rows = sqlx::query!("SELECT name, standing FROM probes").fetch_all(&self.pool).await?;
        Ok(rows.into_iter().map(|r| (r.name, parse_standing(&r.standing))).collect())
    }

    pub async fn latest_probe_seen(&self) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar!("SELECT MAX(last_seen) FROM probes").fetch_one(&self.pool).await?)
    }
}

impl Store {
    /// The probe a live (unrevoked) console token is bound to.
    pub async fn probe_for_token(&self, token_hash: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar!(
            "SELECT probe FROM probe_tokens WHERE token_hash = $1 AND revoked_at IS NULL",
            token_hash
        )
        .fetch_optional(&self.pool)
        .await?)
    }
}
