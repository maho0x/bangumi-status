//! Scratch databases for integration tests.
//!
//! Tests need `BGS_TEST_DSN` pointing at a PostgreSQL server where the role
//! may create databases; each test gets its own fresh database, dropped
//! afterwards. Without it the tests skip, like the Go suite did.

#![allow(dead_code)]

use bgs_aggregator::store::Store;
use sqlx::Connection;

pub struct ScratchDb {
    pub store: Store,
    pub dsn: String,
    admin_dsn: String,
    name: String,
}

impl ScratchDb {
    /// A migrated scratch database, or `None` when no test server is set.
    pub async fn new() -> Option<Self> {
        let admin_dsn = std::env::var("BGS_TEST_DSN").ok().filter(|v| !v.is_empty())?;
        let name = format!("bgs_test_{}", rand::random::<u64>());
        let mut admin = sqlx::PgConnection::connect(&admin_dsn).await.expect("connect BGS_TEST_DSN");
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(r#"CREATE DATABASE "{name}""#)))
            .execute(&mut admin)
            .await
            .expect("create scratch database");
        let dsn = with_database(&admin_dsn, &name);
        let store = Store::open(&dsn).await.expect("open scratch database");
        Some(Self { store, dsn, admin_dsn, name })
    }

    pub async fn drop(self) {
        self.store.pool().close().await;
        if let Ok(mut admin) = sqlx::PgConnection::connect(&self.admin_dsn).await {
            let _ =
                sqlx::raw_sql(sqlx::AssertSqlSafe(format!(r#"DROP DATABASE IF EXISTS "{}" WITH (FORCE)"#, self.name)))
                    .execute(&mut admin)
                    .await;
        }
    }
}

/// Replaces the database path of a `postgres://` DSN.
fn with_database(dsn: &str, db: &str) -> String {
    let (base, query) = dsn.split_once('?').map_or((dsn, None), |(b, q)| (b, Some(q)));
    let host_end = base.find("://").map(|i| i + 3).unwrap_or(0);
    let base = match base[host_end..].find('/') {
        Some(i) => &base[..host_end + i],
        None => base,
    };
    match query {
        Some(q) => format!("{base}/{db}?{q}"),
        None => format!("{base}/{db}"),
    }
}

/// Skips the calling test when no scratch server is configured.
#[macro_export]
macro_rules! scratch_db {
    () => {
        match common::ScratchDb::new().await {
            Some(db) => db,
            None => {
                eprintln!("skipping: BGS_TEST_DSN not set");
                return;
            }
        }
    };
}
