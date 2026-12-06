//! The status page's single live connection, plus reactions and the
//! "people watching" counter it carries.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use bgs_proto::api::ReactionCount;
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use super::{App, client_ip, internal, json, now, text};

/// The chii.in TV smiles a visitor can throw at the page.
const REACTION_IDS: [i64; 12] = [15, 23, 40, 41, 44, 46, 49, 51, 65, 83, 101, 102];

#[derive(Deserialize)]
pub struct EventsQuery {
    uid: Option<String>,
}

/// `GET /api/events` multiplexes
///
/// ```text
/// event: status     the full status snapshot, on every refresh
/// event: viewers    {viewers, updated_at}, whenever a page opens or closes
/// event: reactions  reaction counts, flagged with the caller's own (?uid=)
/// ```
///
/// Each open stream counts as one viewer.
pub async fn events(State(app): State<Arc<App>>, Query(q): Query<EventsQuery>) -> Response {
    let uid = user_id(q.uid.as_deref().unwrap_or_default());
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(8);
    tokio::spawn(stream(app, uid, tx));
    let mut res = Sse::new(ReceiverStream::new(rx))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(25)).text("ping"))
        .into_response();
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // Disable proxy buffering.
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    res
}

async fn stream(app: Arc<App>, uid: String, tx: mpsc::Sender<Result<Event, Infallible>>) {
    let _viewer = ViewerGuard::new(app.clone());
    let mut status = app.status.watch();
    let mut viewers = app.viewers_tx.subscribe();
    let mut reactions = app.reactions_tx.subscribe();
    status.borrow_and_update();
    viewers.borrow_and_update();
    reactions.borrow_and_update();

    let send_status = async |tx: &mpsc::Sender<_>| match app.status.get() {
        Some(o) => send(tx, "status", &*o).await,
        None => true,
    };
    let send_viewers = async |tx: &mpsc::Sender<_>| {
        let n = app.viewers.load(Ordering::Relaxed);
        send(tx, "viewers", &serde_json::json!({ "viewers": n, "updated_at": now() })).await
    };
    let send_reactions = async |tx: &mpsc::Sender<_>| match reactions_for(&app, &uid).await {
        Ok(r) => send(tx, "reactions", &r).await,
        Err(_) => false, // the client's EventSource reconnects
    };

    if !(send_status(&tx).await && send_viewers(&tx).await && send_reactions(&tx).await) {
        return;
    }
    loop {
        let ok = tokio::select! {
            _ = tx.closed() => return,
            r = status.changed() => r.is_ok() && send_status(&tx).await,
            r = viewers.changed() => r.is_ok() && send_viewers(&tx).await,
            r = reactions.changed() => r.is_ok() && send_reactions(&tx).await,
        };
        if !ok {
            return;
        }
    }
}

async fn send<T: serde::Serialize>(tx: &mpsc::Sender<Result<Event, Infallible>>, name: &str, v: &T) -> bool {
    match serde_json::to_string(v) {
        Ok(data) => tx.send(Ok(Event::default().event(name).data(data))).await.is_ok(),
        Err(_) => false,
    }
}

/// Counts one open status page for as long as it lives.
pub struct ViewerGuard(Arc<App>);

impl ViewerGuard {
    pub fn new(app: Arc<App>) -> Self {
        let n = app.viewers.fetch_add(1, Ordering::Relaxed) + 1;
        viewers_changed(&app, n);
        Self(app)
    }
}

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        let n = self.0.viewers.fetch_sub(1, Ordering::Relaxed) - 1;
        viewers_changed(&self.0, n);
    }
}

fn viewers_changed(app: &Arc<App>, n: i64) {
    app.viewers_tx.send_replace(n);
    let app = app.clone();
    tokio::spawn(async move { record_traffic(&app).await });
}

/// Folds the current viewer count into this minute's peak and persists the
/// minute whenever its peak rises. Also runs once a minute so a steady
/// audience still gets a row. A once-a-minute snapshot alone would miss a
/// visitor who reads for 20 s between ticks.
pub async fn record_traffic(app: &App) {
    let n = app.viewers.load(Ordering::Relaxed).max(0) as i32;
    let now = now();
    let minute = now - now % 60;
    let write = {
        let mut p = app.traffic_peak.lock().expect("traffic lock");
        if p.0 != minute {
            *p = (minute, n);
            true
        } else if n > p.1 {
            p.1 = n;
            true
        } else {
            false
        }
    };
    if write && let Err(err) = app.store.insert_traffic(minute, n).await {
        tracing::warn!(%err, "traffic sample");
    }
}

fn user_id(raw: &str) -> String {
    let id = raw.trim();
    if id.len() > 128 { String::new() } else { id.to_string() }
}

async fn reactions_for(app: &App, uid: &str) -> anyhow::Result<Vec<ReactionCount>> {
    let counts: HashMap<i64, i64> = match app.reaction_counts.get(&()) {
        Some(c) => c,
        None => {
            let c = app.store.reaction_counts().await?;
            app.reaction_counts.put((), c.clone());
            c
        }
    };
    let mine = app.store.user_reactions(uid).await?;
    Ok(REACTION_IDS
        .iter()
        .map(|id| ReactionCount { emoji_id: *id, count: counts.get(id).copied().unwrap_or(0), mine: mine.contains(id) })
        .collect())
}

fn header_uid(headers: &HeaderMap) -> String {
    user_id(headers.get("x-user-id").and_then(|v| v.to_str().ok()).unwrap_or_default())
}

pub async fn reactions(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    match reactions_for(&app, &header_uid(&headers)).await {
        Ok(r) => json("no-store", &r),
        Err(err) => internal(err),
    }
}

#[derive(Deserialize)]
struct ReactBody {
    emoji_id: i64,
}

pub async fn react(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let uid = header_uid(&headers);
    if uid.len() < 8 {
        return text(StatusCode::BAD_REQUEST, "missing or invalid X-User-ID");
    }
    if body.len() > 1024 {
        return text(StatusCode::BAD_REQUEST, "bad request");
    }
    let Ok(b) = serde_json::from_slice::<ReactBody>(&body) else {
        return text(StatusCode::BAD_REQUEST, "bad request");
    };
    if !REACTION_IDS.contains(&b.emoji_id) {
        return text(StatusCode::BAD_REQUEST, "unknown emoji_id");
    }
    let ip = client_ip(&headers, Some(peer));
    if !app.reaction_limit.allow(&ip) {
        return text(StatusCode::TOO_MANY_REQUESTS, "too many requests");
    }
    if let Err(err) = app.store.add_reaction(b.emoji_id as i16, &uid, &ip).await {
        return internal(err);
    }
    app.reaction_counts.clear();
    app.reactions_tx.send_modify(|v| *v += 1);
    StatusCode::NO_CONTENT.into_response()
}

/// Drops expired reactions (reads already ignore them).
pub async fn purge_reactions(app: &App) {
    if let Err(err) = app.store.purge_reactions().await {
        tracing::warn!(%err, "purge reactions");
        return;
    }
    app.reaction_counts.clear();
}
