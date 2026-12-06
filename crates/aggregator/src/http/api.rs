//! Public JSON endpoints. Shapes and cache headers match the Go aggregator.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use bgs_core::cst;
use bgs_proto::Status;
use bgs_proto::api::IncidentHistory;
use serde::Deserialize;

use super::{App, internal, json, now, raw, text};
use crate::store::Series;

/// `GET /api/status`: answered from memory. `no-cache`, not `no-store`: edge
/// caches may keep a copy but must revalidate.
pub async fn status(State(app): State<Arc<App>>) -> Response {
    match app.status.get() {
        Some(o) => json("no-cache", &*o),
        None => text(StatusCode::SERVICE_UNAVAILABLE, "status cache is warming up"),
    }
}

/// `GET /api/mini`: a badge-sized summary of the two main sites.
pub async fn mini(State(app): State<Arc<App>>) -> Response {
    let (worst, updated_at) = match app.status.get() {
        Some(o) => (
            o.components
                .iter()
                .filter(|c| c.domain == "bgm.tv" || c.domain == "bangumi.tv")
                .map(|c| c.status)
                .reduce(Status::worst)
                .unwrap_or(Status::None),
            o.updated_at,
        ),
        None => (Status::None, 0),
    };
    json(
        "public, max-age=20",
        &serde_json::json!({ "status": worst, "message": worst.message(), "updated_at": updated_at }),
    )
}

#[derive(Deserialize)]
pub struct RangeQuery {
    range: Option<String>,
}

/// `?range=` is 24h (default), 7d, 30d or all.
fn range(q: &RangeQuery) -> (i64, i64) {
    let now = now();
    match q.range.as_deref() {
        Some("7d") => (now - 7 * 86_400, 600),
        Some("30d") => (now - 30 * 86_400, 3600),
        Some("all") => (0, 21_600),
        _ => (now - 86_400, 0),
    }
}

async fn series(app: &App, s: Series, q: RangeQuery) -> Response {
    let (since, bucket) = range(&q);
    match app.store.points(s, since, bucket).await {
        Ok(pts) => json("public, max-age=60", &pts),
        Err(err) => internal(err),
    }
}

pub async fn online(State(app): State<Arc<App>>, Query(q): Query<RangeQuery>) -> Response {
    series(&app, Series::Online, q).await
}

pub async fn traffic(State(app): State<Arc<App>>, Query(q): Query<RangeQuery>) -> Response {
    series(&app, Series::Traffic, q).await
}

pub async fn wiki_stats(State(app): State<Arc<App>>) -> Response {
    match app.store.wiki_stats().await {
        Ok((data, scraped_at)) => json(
            "public, max-age=300",
            &serde_json::json!({
                "updated_at": now(),
                "scraped_at": scraped_at,
                "source_url": app.cfg.wiki_stats_url,
                "data": data,
            }),
        ),
        Err(err) => internal(err),
    }
}

pub async fn probes(State(app): State<Arc<App>>) -> Response {
    match app.store.list_probes(now()).await {
        Ok(ps) => json("", &ps),
        Err(err) => internal(err),
    }
}

pub async fn health(State(app): State<Arc<App>>) -> Response {
    match app.store.health().await {
        Ok(mut m) => {
            m.insert("now".into(), now().into());
            json("", &m)
        }
        Err(err) => internal(err),
    }
}

const INCIDENT_MONTHS_MAX: i64 = 24;

#[derive(Deserialize)]
pub struct IncidentQuery {
    from: Option<String>,
    to: Option<String>,
    months: Option<String>,
}

/// Resolves the `[from, to)` a caller asked for. The page passes explicit
/// bounds (it groups by the viewer's calendar); a bare call gets `months`
/// (default 3) whole CST months up to the end of the current one.
pub fn incident_window(q: &IncidentQuery, now: i64) -> Result<(i64, i64), &'static str> {
    let blank = |v: &Option<String>| v.as_deref().is_none_or(str::is_empty);
    if blank(&q.from) && blank(&q.to) {
        let months = match q.months.as_deref().filter(|m| !m.is_empty()) {
            None => 3,
            Some(m) => match m.parse::<i64>() {
                Ok(n) if n >= 1 => n.min(INCIDENT_MONTHS_MAX),
                _ => return Err("bad months"),
            },
        };
        let today = cst::date(now);
        let end = today.first_of_month().checked_add(jiff::Span::new().months(1)).map_err(|_| "bad date")?;
        let start = end.checked_sub(jiff::Span::new().months(months)).map_err(|_| "bad date")?;
        return Ok((cst::date_start(start), cst::date_start(end)));
    }
    let from: i64 = q.from.as_deref().unwrap_or_default().parse().map_err(|_| "bad from")?;
    let to: i64 = q.to.as_deref().unwrap_or_default().parse().map_err(|_| "bad to")?;
    if to <= from {
        return Err("to must be after from");
    }
    if to - from > INCIDENT_MONTHS_MAX * 31 * 86_400 {
        return Err("window too large");
    }
    Ok((from, to))
}

/// `GET /api/incidents`: one window of the archive, cached for 5 minutes.
pub async fn incidents(State(app): State<Arc<App>>, Query(q): Query<IncidentQuery>) -> Response {
    let now = now();
    let (from, to) = match incident_window(&q, now) {
        Ok(w) => w,
        Err(msg) => return text(StatusCode::BAD_REQUEST, msg),
    };
    if let Some(body) = app.incident_pages.get(&(from, to)) {
        return raw("application/json; charset=utf-8", "public, max-age=300", body);
    }
    let page = async {
        let incidents = app.store.list_incidents(from, to, now).await?;
        let earliest_ts = app.store.earliest_incident_ts().await?;
        anyhow::Ok(IncidentHistory { incidents, from, to, earliest_ts })
    };
    match page.await.and_then(|p| Ok(bytes::Bytes::from(serde_json::to_vec(&p)?))) {
        Ok(body) => {
            app.incident_pages.put((from, to), body.clone());
            raw("application/json; charset=utf-8", "public, max-age=300", body)
        }
        Err(err) => internal(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(from: &str, to: &str, months: &str) -> IncidentQuery {
        let s = |v: &str| (!v.is_empty()).then(|| v.to_string());
        IncidentQuery { from: s(from), to: s(to), months: s(months) }
    }

    #[test]
    fn windows() {
        let now = 1_796_528_000; // 2026-12-06 CST
        // Default: Oct, Nov, Dec 2026 (CST).
        let (from, to) = incident_window(&q("", "", ""), now).unwrap();
        assert_eq!(cst::day_label(from), "2026-10-01");
        assert_eq!(cst::day_label(to), "2027-01-01");
        assert_eq!(from, cst::day_start(from));
        let (from, _) = incident_window(&q("", "", "1"), now).unwrap();
        assert_eq!(cst::day_label(from), "2026-12-01");
        assert_eq!(incident_window(&q("", "", "0"), now), Err("bad months"));
        assert_eq!(incident_window(&q("10", "20", ""), now), Ok((10, 20)));
        assert_eq!(incident_window(&q("20", "10", ""), now), Err("to must be after from"));
        assert_eq!(incident_window(&q("x", "10", ""), now), Err("bad from"));
    }
}
