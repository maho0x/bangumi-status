//! The HTTP surface end to end: ingest → engine → snapshot → API.

mod common;

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use bgs_aggregator::config::Config;
use bgs_aggregator::http::{self, App};
use bgs_aggregator::monitor::Monitor;
use bgs_aggregator::status::StatusService;
use bgs_core::engine::Params;
use bgs_proto::api::{IncidentHistory, Overall};
use bgs_proto::v2::Plan;
use bgs_proto::{Kind, Status};
use http_body_util::BodyExt;
use tower::ServiceExt;

const SECRET: &str = "test-secret";

async fn send(app: &Router, req: Request<Body>) -> (StatusCode, Vec<u8>) {
    let res = app.clone().oneshot(req).await.unwrap();
    let code = res.status();
    (code, res.into_body().collect().await.unwrap().to_bytes().to_vec())
}

fn ingest(token: &str, probe: &str, region: &str, ts: i64, status: &str) -> Request<Body> {
    let body = serde_json::json!({
        "probe": probe,
        "region": region,
        "results": [
            {"ts": ts, "domain": "bgm.tv", "kind": "auth", "status": status, "latency_ms": 900, "http_code": 502},
            {"ts": ts, "domain": "bgm.tv", "kind": "guest", "status": "ok", "latency_ms": 100, "http_code": 200},
        ],
    });
    Request::post("/api/ingest")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn ingest_to_status() {
    let db = scratch_db!();
    let store = db.store.clone();
    let now = bgs_aggregator::now();
    store.ensure_partitions(now, 2).await.unwrap();
    let cfg = Config {
        ingest_secret: Some(SECRET.into()),
        token_prefixes: vec![("op-token".into(), "op-".into())],
        ..Config::default()
    };
    let monitor = Monitor::start(store.clone(), Params::default(), now).await.unwrap();
    let status = StatusService::new(store.clone(), monitor.clone(), None);
    let notifier = bgs_aggregator::notify::start(&cfg, store.clone(), monitor.clone(), status.clone()).unwrap();
    let app = App::new(cfg, store.clone(), monitor.clone(), status.clone(), notifier, 0);
    let router = http::router(app).layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1))));

    // Warming up: no snapshot yet.
    let (code, _) = send(&router, Request::get("/api/status").body(Body::empty()).unwrap()).await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);

    // Auth failures.
    assert_eq!(send(&router, ingest("wrong", "a", "jp", now, "down")).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&router, ingest("op-token", "bob-1", "jp", now, "down")).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&router, ingest(SECRET, "a", "xx", now, "down")).await.0, StatusCode::BAD_REQUEST);

    // Three probes in three regions see the site down, over two ticks.
    for (i, tick) in [now - 20, now].into_iter().enumerate() {
        for (probe, region, token) in [("a", "jp", SECRET), ("b", "us", SECRET), ("op-c", "de", "op-token")] {
            let (code, body) = send(&router, ingest(token, probe, region, tick - 5 + i as i64, "down")).await;
            assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        }
        monitor.tick(tick).await.unwrap();
    }
    status.refresh(now).await.unwrap();

    let (code, body) = send(&router, Request::get("/api/status").body(Body::empty()).unwrap()).await;
    assert_eq!(code, StatusCode::OK);
    let o: Overall = serde_json::from_slice(&body).unwrap();
    assert_eq!(o.status, Status::Down);
    let auth = o.components.iter().find(|c| c.domain == "bgm.tv" && c.kind == Kind::Auth).unwrap();
    assert_eq!(auth.status, Status::Down);
    assert!(auth.since.is_some());
    assert_eq!(auth.probe_views.len(), 3);
    assert!(auth.incidents.iter().any(|i| i.ongoing));
    let guest = o.components.iter().find(|c| c.domain == "bgm.tv" && c.kind == Kind::Guest).unwrap();
    assert_eq!(guest.status, Status::Ok);
    assert_eq!(o.probes.len(), 3);

    let (_, body) = send(&router, Request::get("/api/mini").body(Body::empty()).unwrap()).await;
    let mini: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(mini["status"], "down");

    let (code, body) = send(&router, Request::get("/api/incidents?months=1").body(Body::empty()).unwrap()).await;
    assert_eq!(code, StatusCode::OK);
    let h: IncidentHistory = serde_json::from_slice(&body).unwrap();
    assert_eq!(h.incidents.len(), 1);
    assert!(h.incidents[0].incident.ongoing);

    // Plans need a token that covers the probe.
    let plan_req = |token: &str, probe: &str| {
        Request::get(format!("/api/v2/probe/plan?probe={probe}"))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(send(&router, plan_req("op-token", "a")).await.0, StatusCode::BAD_REQUEST);
    let (code, body) = send(&router, plan_req("op-token", "op-c")).await;
    assert_eq!(code, StatusCode::OK);
    let plan: Plan = serde_json::from_slice(&body).unwrap();
    assert_eq!(plan.targets.len(), bgs_core::target::ALL.len());
    assert!(plan.signatures.iter().any(|s| s.name == bgs_core::target::SIG_CHOBITS_MYSQL));

    // Reactions.
    let react = |uid: &str, id: i64| {
        Request::post("/api/reactions")
            .header("x-user-id", uid)
            .body(Body::from(serde_json::json!({"emoji_id": id}).to_string()))
            .unwrap()
    };
    assert_eq!(send(&router, react("short", 40)).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(send(&router, react("user-12345678", 7)).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(send(&router, react("user-12345678", 40)).await.0, StatusCode::NO_CONTENT);

    // Unknown API paths 404; everything else falls back to the SPA.
    assert_eq!(send(&router, Request::get("/api/nope").body(Body::empty()).unwrap()).await.0, StatusCode::NOT_FOUND);
    let res = router.clone().oneshot(Request::get("/history").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(res.headers()["x-frame-options"], "DENY");
    db.drop().await;
}
