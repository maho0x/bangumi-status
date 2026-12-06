//! Store queries against a real PostgreSQL (see `common`).

mod common;

use bgs_aggregator::store::{CheckRow, ProbeMeta, Series};
use bgs_core::engine::{Incident, IncidentType, Standing};
use bgs_core::evidence::Class;
use bgs_core::target::ComponentKey;
use bgs_proto::{Kind, Status};

const DAY: i64 = 1_796_486_400; // 2026-12-06 00:00 CST

fn check(ts: i64, probe: &str, status: Status, err: Option<&str>) -> CheckRow {
    CheckRow {
        ts,
        probe: probe.into(),
        region: "jp".into(),
        domain: "bgm.tv".into(),
        kind: Kind::Auth,
        status,
        latency_ms: 100,
        http_code: Some(200),
        err: err.map(Into::into),
        source: None,
        evidence: None,
        signature: None,
        ttfb_ms: None,
        probe_version: None,
        cred_fp: None,
    }
}

#[tokio::test]
async fn checks_round_trip_and_partitions() {
    let db = scratch_db!();
    let s = &db.store;
    s.ensure_partitions(DAY + 3600, 2).await.unwrap();

    let mut v2 = check(DAY + 3600, "b", Status::Down, Some("signature chobits_mysql"));
    v2.source = Some(2);
    v2.evidence = Some(Class::Signature);
    v2.signature = Some("chobits_mysql".into());
    v2.ttfb_ms = Some(80);
    let rows = vec![
        // A row as the Go aggregator stored it: evidence re-derived on read.
        check(DAY + 3600, "a", Status::Degraded, Some("auth 401")),
        v2,
        check(DAY + 3601, "c", Status::Ok, None),
    ];
    s.insert_checks(&rows).await.unwrap();
    let got = s.checks_since(DAY).await.unwrap();
    assert_eq!(got.len(), 3);
    let a = got.iter().find(|r| r.probe == "a").unwrap();
    assert_eq!(a.evidence().class, Class::Credential);
    let b = got.iter().find(|r| r.probe == "b").unwrap();
    assert_eq!(b, &rows[1]);
    assert!(b.evidence().capable);

    let totals = s.day_totals(DAY).await.unwrap();
    assert_eq!(totals.len(), 1);
    assert_eq!((totals[0].day_start, totals[0].total), (DAY, 3));
    let bad = s.bad_minutes(DAY).await.unwrap();
    assert_eq!(bad.len(), 1);
    assert_eq!((bad[0].minute, bad[0].down, bad[0].degrade), (DAY + 3600, 1, 1));

    // Retention drops whole UTC-day partitions before the cutoff only.
    let dropped = s.drop_partitions_before(DAY + 5 * 86_400).await.unwrap();
    assert!(dropped >= 1);
    assert!(s.checks_since(0).await.unwrap().is_empty());
    db.drop().await;
}

#[tokio::test]
async fn engine_incidents_lifecycle() {
    let db = scratch_db!();
    let s = &db.store;
    let key = ComponentKey::new("bgm.tv", Kind::Auth);
    // A Go-walked window with the same start is replaced by the engine's.
    sqlx::query(
        "INSERT INTO incidents (domain, kind, start_ts, end_ts, status, peak_down, peak_total) VALUES ('bgm.tv','auth',$1,$2,'degraded',2,3)",
    )
    .bind(DAY + 100)
    .bind(DAY + 160)
    .execute(s.pool())
    .await
    .unwrap();

    let mut inc = Incident {
        r#type: IncidentType::Availability,
        start_ts: DAY + 100,
        end_ts: None,
        last_bad_ts: DAY + 400,
        status: Status::Down,
        current: Status::Down,
        peak_down: 9,
        peak_total: 10,
        reason: "signature:chobits_mysql".into(),
    };
    s.upsert_incident(&key, &inc).await.unwrap();
    let open = s.open_incidents().await.unwrap();
    assert_eq!(open, vec![(key.clone(), DAY + 100, IncidentType::Availability)]);

    let rows = s.incidents_since(DAY).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].ongoing);
    assert_eq!(rows[0].end_ts, DAY + 400);
    assert_eq!(rows[0].to_api(DAY + 1000).end_ts, DAY + 1000, "ongoing windows end now");

    inc.end_ts = Some(DAY + 900);
    s.upsert_incident(&key, &inc).await.unwrap();
    assert!(s.open_incidents().await.unwrap().is_empty());
    let page = s.list_incidents(DAY, DAY + 86_400, DAY + 1000).await.unwrap();
    assert_eq!(page.len(), 1);
    let h = &page[0];
    assert_eq!((h.incident.end_ts, h.incident.duration_s, h.incident.ongoing), (DAY + 900, 800, false));
    assert_eq!(h.incident.reason.as_deref(), Some("signature:chobits_mysql"));
    assert_eq!(h.label, bgs_core::target::label("bgm.tv", Kind::Auth));
    assert_eq!(s.earliest_incident_ts().await.unwrap(), Some(DAY + 100));

    // Orphan cleanup closes a row the engine lost track of.
    let other = ComponentKey::new("bangumi.tv", Kind::Auth);
    s.upsert_incident(&other, &Incident { start_ts: DAY + 50, ..inc.clone() }.open()).await.unwrap();
    s.close_incident(&other, DAY + 50, DAY + 70).await.unwrap();
    assert!(s.open_incidents().await.unwrap().is_empty());
    db.drop().await;
}

trait Open {
    fn open(self) -> Self;
}
impl Open for Incident {
    fn open(mut self) -> Self {
        self.end_ts = None;
        self
    }
}

#[tokio::test]
async fn series_filter_and_buckets() {
    let db = scratch_db!();
    let s = &db.store;
    // 100, 100, 250 (isolated spike), 100, 160 (ramp), 170
    for (i, v) in [100, 100, 250, 100, 160, 170].into_iter().enumerate() {
        s.insert_online(DAY + 60 * i as i64 + 7, v).await.unwrap();
    }
    let raw = s.points(Series::Online, DAY, 0).await.unwrap();
    let counts: Vec<i64> = raw.iter().map(|p| p.count).collect();
    assert_eq!(counts, [100, 100, 100, 160, 170]);
    assert!(raw.iter().all(|p| p.low.is_none() && p.peak.is_none()));
    let bucketed = s.points(Series::Online, DAY, 600).await.unwrap();
    assert_eq!(bucketed.len(), 1);
    assert_eq!((bucketed[0].low, bucketed[0].peak), (Some(100), Some(170)));
    assert_eq!(s.latest_online().await.unwrap(), 170);

    s.insert_traffic(DAY + 5, 3).await.unwrap();
    s.insert_traffic(DAY + 30, 2).await.unwrap();
    let t = s.points(Series::Traffic, DAY, 0).await.unwrap();
    assert_eq!(t.len(), 1);
    assert_eq!((t[0].ts, t[0].count), (DAY, 3), "per-minute peak");
    db.drop().await;
}

#[tokio::test]
async fn probes_reactions_and_config() {
    let db = scratch_db!();
    let s = &db.store;
    let now = DAY + 1000;
    let v2 = ProbeMeta { protocol: 2, version: Some("2.0.0".into()), build: None };
    s.upsert_probe("new-1", "de", now, &v2, Standing::Probation).await.unwrap();
    // A later report keeps the stored standing.
    s.upsert_probe("new-1", "de", now + 60, &ProbeMeta { protocol: 2, ..Default::default() }, Standing::Active)
        .await
        .unwrap();
    s.upsert_probe("old-1", "jp", now - 600, &ProbeMeta { protocol: 1, ..Default::default() }, Standing::Active)
        .await
        .unwrap();
    let ps = s.list_probes(now + 60).await.unwrap();
    assert_eq!(ps.iter().map(|p| (p.name.as_str(), p.online)).collect::<Vec<_>>(), [("new-1", true), ("old-1", false)]);
    assert_eq!(ps[0].standing.as_deref(), Some("probation"));
    assert_eq!(ps[0].version.as_deref(), Some("2.0.0"), "version survives a report without one");
    assert_eq!(s.standings().await.unwrap()["new-1"], Standing::Probation);

    sqlx::query(
        "INSERT INTO probe_tokens (token_hash, probe, created_at) VALUES ('h1', 'new-1', 0), ('h2', 'old-1', 0)",
    )
    .execute(s.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE probe_tokens SET revoked_at = 1 WHERE token_hash = 'h2'").execute(s.pool()).await.unwrap();
    assert_eq!(s.probe_for_token("h1").await.unwrap().as_deref(), Some("new-1"));
    assert_eq!(s.probe_for_token("h2").await.unwrap(), None, "revoked");

    s.add_reaction(40, "user-aaaa", "1.2.3.4").await.unwrap();
    s.add_reaction(40, "user-aaaa", "1.2.3.4").await.unwrap();
    s.add_reaction(15, "user-bbbb", "1.2.3.5").await.unwrap();
    let counts = s.reaction_counts().await.unwrap();
    assert_eq!((counts[&40], counts[&15]), (2, 1));
    assert!(s.user_reactions("user-aaaa").await.unwrap().contains(&40));
    s.purge_reactions().await.unwrap();
    assert_eq!(s.reaction_counts().await.unwrap().len(), 2, "nothing expired yet");

    assert_eq!(s.get_config("k").await.unwrap(), None);
    s.set_config("k", "v1").await.unwrap();
    s.set_config("k", "v2").await.unwrap();
    assert_eq!(s.get_config("k").await.unwrap().as_deref(), Some("v2"));
    let h = s.health().await.unwrap();
    assert!(h.contains_key("check_rows") && h["latest"] == serde_json::json!(now + 60));
    db.drop().await;
}
