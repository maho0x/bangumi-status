//! PostgreSQL persistence. Queries are checked against the schema at compile
//! time (`cargo sqlx prepare` keeps `.sqlx/` current for offline builds).

use std::time::Duration;

use anyhow::{Context, Result};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

mod checks;
mod console;
mod incidents;
mod kv;
mod outbox;
mod probes;
mod reactions;
mod series;
mod state;
mod wiki;

pub use checks::CheckRow;
pub use console::{OperatorRow, ProbeRow, SealedTokens, SignatureRow, WatchedProbe};
pub use incidents::IncidentRow;
pub use outbox::{NewMessage, OutboxRow};
pub use probes::ProbeMeta;
pub use series::Series;

#[derive(Clone)]
pub struct Store {
    pool: PgPool,
}

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

impl Store {
    /// Connects and applies pending migrations (under sqlx's advisory lock).
    pub async fn open(dsn: &str) -> Result<Self> {
        let pool = PgPoolOptions::new()
            // Small on purpose: history refreshes must never starve ingest.
            .max_connections(8)
            .max_lifetime(Duration::from_secs(1800))
            .acquire_timeout(Duration::from_secs(10))
            .connect(dsn)
            .await
            .context("connect")?;
        MIGRATOR.run(&pool).await.context("migrate")?;
        Ok(Self { pool })
    }

    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }
}

/// Masks the password so a DSN can be logged.
pub fn redact_dsn(dsn: &str) -> String {
    match (dsn.find("://"), dsn.rfind('@')) {
        (Some(scheme), Some(at)) if at > scheme => {
            let creds = &dsn[scheme + 3..at];
            match creds.split_once(':') {
                Some((user, _)) => format!("{}{user}:***{}", &dsn[..scheme + 3], &dsn[at..]),
                None => dsn.to_string(),
            }
        }
        _ => dsn.to_string(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn redacts_password() {
        assert_eq!(super::redact_dsn("postgres://u:secret@h:5432/db"), "postgres://u:***@h:5432/db");
        assert_eq!(super::redact_dsn("postgres://h/db"), "postgres://h/db");
    }
}
