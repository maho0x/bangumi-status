//! The HTTP surface: probe ingest (v1 and v2), the public JSON/Atom API, the
//! live event stream and the embedded frontend.

use std::sync::atomic::AtomicI64;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use bgs_core::target::Catalog;
use bgs_proto::v2::Release;
use tokio::sync::{Notify, watch};
use tower_http::set_header::SetResponseHeaderLayer;

use crate::auth::IngestAuth;
use crate::cache::{RateLimiter, TtlMap};
use crate::config::Config;
use crate::console::Console;
use crate::monitor::Monitor;
use crate::notify::{self, Notifier};
use crate::status::StatusService;
use crate::store::Store;

mod api;
mod events;
mod feed;
mod ingest;
mod spa;

pub use events::{purge_reactions, record_traffic};

/// Shared state behind every handler.
pub struct App {
    pub cfg: Config,
    pub store: Store,
    pub monitor: Arc<Monitor>,
    pub status: Arc<StatusService>,
    pub notifier: Arc<Notifier>,
    pub auth: IngestAuth,
    pub console: Console,
    /// Error-page signatures, extendable at runtime.
    pub catalog: RwLock<Catalog>,
    /// Newest signed probe release, offered in plans.
    pub release: RwLock<Option<Release>>,
    /// Pokes the snapshot refresher after ingest.
    pub refresh: Notify,

    /// Open status-page event streams: "people watching now".
    pub viewers: AtomicI64,
    pub viewers_tx: watch::Sender<i64>,
    /// Bumped on every reaction.
    pub reactions_tx: watch::Sender<u64>,
    pub reaction_limit: RateLimiter,
    pub reaction_counts: TtlMap<(), std::collections::HashMap<i64, i64>>,
    pub feeds: TtlMap<String, bytes::Bytes>,
    pub incident_pages: TtlMap<(i64, i64), bytes::Bytes>,
    /// Last persisted online count; rows are written only on change.
    pub last_online: Mutex<i32>,
    /// `(minute, peak)` of concurrent viewers.
    pub traffic_peak: Mutex<(i64, i32)>,
}

impl App {
    pub fn new(
        cfg: Config,
        store: Store,
        monitor: Arc<Monitor>,
        status: Arc<StatusService>,
        notifier: Arc<Notifier>,
        last_online: i32,
    ) -> Arc<Self> {
        let auth = IngestAuth::new(cfg.ingest_secret.clone(), cfg.token_prefixes.clone(), store.clone());
        let console = Console::new(&cfg);
        Arc::new(Self {
            cfg,
            store,
            monitor,
            status,
            notifier,
            auth,
            console,
            catalog: RwLock::new(Catalog::default()),
            release: RwLock::new(None),
            refresh: Notify::new(),
            viewers: AtomicI64::new(0),
            viewers_tx: watch::channel(0).0,
            reactions_tx: watch::channel(0).0,
            reaction_limit: RateLimiter::new(300, Duration::from_secs(60)),
            reaction_counts: TtlMap::new(Duration::from_secs(2), 1),
            feeds: TtlMap::new(Duration::from_secs(300), 8),
            incident_pages: TtlMap::new(Duration::from_secs(300), 64),
            last_online: Mutex::new(last_online),
            traffic_peak: Mutex::new((0, 0)),
        })
    }
}

pub fn router(app: Arc<App>) -> Router {
    let api = Router::new()
        .route("/api/ingest", post(ingest::v1).layer(DefaultBodyLimit::max(1 << 20)))
        .route("/api/v2/probe/plan", get(ingest::plan))
        .route("/api/v2/probe/report", post(ingest::v2).layer(DefaultBodyLimit::max(1 << 20)))
        .route("/api/status", get(api::status))
        .route("/api/mini", get(api::mini))
        .route("/api/online", get(api::online))
        .route("/api/traffic", get(api::traffic))
        .route("/api/wiki-stats", get(api::wiki_stats))
        .route("/api/probes", get(api::probes))
        .route("/api/health", get(api::health))
        .route("/api/feed.atom", get(feed::atom))
        .route("/api/incidents", get(api::incidents))
        .route("/api/reactions", get(events::reactions).post(events::react))
        .route("/api/events", get(events::events))
        .route("/api/qqbot/callback", post(notify::qq::callback).layer(DefaultBodyLimit::max(64 << 10)))
        .merge(crate::console::router().layer(DefaultBodyLimit::max(64 << 10)))
        .route("/api/{*rest}", axum::routing::any(|| async { StatusCode::NOT_FOUND }));
    api.fallback(spa::serve)
        .with_state(app)
        .layer(axum::middleware::from_fn(log_requests))
        .layer(header_layer(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer(header_layer(header::X_FRAME_OPTIONS, "DENY"))
        .layer(header_layer(header::REFERRER_POLICY, "strict-origin-when-cross-origin"))
        .layer(header_layer(HeaderName::from_static("permissions-policy"), "camera=(), microphone=(), geolocation=()"))
}

fn header_layer(name: HeaderName, value: &'static str) -> SetResponseHeaderLayer<HeaderValue> {
    SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value))
}

async fn log_requests(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    let start = std::time::Instant::now();
    let res = next.run(req).await;
    if path != "/api/health" {
        tracing::info!(%method, path, code = res.status().as_u16(), dur_us = start.elapsed().as_micros() as u64, "http");
    }
    res
}

/// JSON with an optional Cache-Control.
pub(crate) fn json<T: serde::Serialize>(cache: &'static str, v: &T) -> Response {
    match serde_json::to_vec(v) {
        Ok(body) => raw("application/json", cache, body),
        Err(err) => internal(err.into()),
    }
}

pub(crate) fn raw(content_type: &'static str, cache: &'static str, body: impl Into<axum::body::Body>) -> Response {
    let mut res = Response::new(body.into());
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if !cache.is_empty() {
        res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    }
    res
}

/// Logs the error and answers 500 without leaking details.
pub(crate) fn internal(err: anyhow::Error) -> Response {
    tracing::error!(err = format!("{err:#}"), "request failed");
    (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response()
}

pub(crate) fn text(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, msg.into()).into_response()
}

/// The caller's address as reported by the reverse proxy.
pub(crate) fn client_ip(headers: &HeaderMap, peer: Option<std::net::SocketAddr>) -> String {
    let h = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).map(str::trim).filter(|v| !v.is_empty());
    if let Some(xff) = h("x-forwarded-for") {
        return xff.split(',').next().unwrap_or_default().trim().to_string();
    }
    if let Some(xr) = h("x-real-ip") {
        return xr.to_string();
    }
    peer.map(|p| p.ip().to_string()).unwrap_or_default()
}

pub(crate) use crate::now;
