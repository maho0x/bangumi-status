//! Public API responses. JSON shapes match the Go aggregator's exactly (new
//! fields are additive and optional) so the frontend and third-party
//! consumers keep working across the rewrite.

use serde::{Deserialize, Serialize};

use crate::{Kind, Status};

/// One sample of a `(ts, value)` series. Raw series carry only `count`;
/// bucketed series carry the bucket average in `count` and its min/max in
/// `low`/`peak`, so the chart can draw a band around the trend.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct OnlinePoint {
    pub ts: i64,
    pub count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub low: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub peak: Option<i64>,
}

/// One daily row scraped from chii.in/wiki/stats. Missing counters read as
/// zero, as they did in Go.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct WikiStatsPoint {
    pub title: String,
    pub date: String,
    pub timestamp: i64,
    pub register_total: i64,
    pub collection_total: i64,
    pub topic_total: i64,
    pub reply_total: i64,
    pub collection_1: i64,
    pub collection_2: i64,
    pub collection_3: i64,
    pub collection_4: i64,
    pub collection_5: i64,
    pub topic_1: i64,
    pub topic_2: i64,
    pub topic_7: i64,
    pub reply_1: i64,
    pub reply_2: i64,
    pub reply_3: i64,
    pub reply_4: i64,
    pub reply_5: i64,
    pub reply_6: i64,
    pub reply_7: i64,
    pub reply_8: i64,
}

/// A `(domain, kind)` pair shown as one row in the UI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Component {
    pub domain: String,
    pub kind: Kind,
    pub label: String,
}

/// A single daily cell of the 30-day strip.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct DayBucket {
    /// YYYY-MM-DD (CST).
    pub day: String,
    /// 0–100, time-weighted from incident windows.
    pub uptime: f64,
    /// Probe checks recorded that day (informational).
    pub total: i64,
    /// Checks that failed outright.
    pub down: i64,
    /// Checks that came back degraded.
    pub degrade: i64,
    /// Worst incident severity touching the day.
    pub status: Status,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ComponentStatus {
    pub domain: String,
    pub kind: Kind,
    pub label: String,
    /// Current rolled-up status.
    pub status: Status,
    /// 0–100 over the strip.
    pub uptime: f64,
    /// When the last confirmed, unresolved incident began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub since: Option<i64>,
    /// The unresolved incident's severity, kept while coverage is lost or
    /// recovery is being confirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub outage_status: Option<Status>,
    /// 30 entries, oldest first.
    pub days: Vec<DayBucket>,
    /// Unix seconds of the newest observation.
    pub last_check: i64,
    /// Each probe's latest observation.
    pub probe_views: Vec<ProbeView>,
    /// Incident windows of the last 14 days, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "ts", ts(optional, as = "Option<Vec<Incident>>"))]
    pub incidents: Vec<Incident>,
    /// Median latency of healthy fresh probes, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub median_latency_ms: Option<i64>,
}

/// A contiguous window where the rolled-up status was not ok.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Incident {
    pub start_ts: i64,
    pub end_ts: i64,
    /// Worst status during the window.
    pub status: Status,
    pub duration_s: i64,
    /// Most probes reporting a failure at once.
    pub peak_down: i64,
    /// Active probes at that peak.
    pub peak_total: i64,
    /// `availability` or `slow`; absent on archived pre-v2 windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub r#type: Option<String>,
    /// What the failing probes saw, e.g. `network`, `server`, `signature:chobits_mysql`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub reason: Option<String>,
    /// Still unresolved.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "ts", ts(optional, as = "Option<bool>"))]
    pub ongoing: bool,
}

/// An [`Incident`] that names its own component, for the history page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct HistoryIncident {
    #[serde(flatten)]
    #[cfg_attr(feature = "ts", ts(flatten))]
    pub incident: Incident,
    pub domain: String,
    pub kind: Kind,
    pub label: String,
}

/// `/api/incidents`: one page of archived incidents plus paging bounds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct IncidentHistory {
    /// Newest first.
    pub incidents: Vec<HistoryIncident>,
    /// Window start (unix seconds, inclusive).
    pub from: i64,
    /// Window end (unix seconds, exclusive).
    pub to: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub earliest_ts: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ProbeView {
    pub probe: String,
    pub region: String,
    pub status: Status,
    pub latency_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub http_code: Option<i64>,
    pub ts: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub err: Option<String>,
    /// Why this probe's vote does not count right now, e.g. `credential`,
    /// `probation`, `stale`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub excluded: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Probe {
    pub name: String,
    pub region: String,
    pub last_seen: i64,
    pub online: bool,
    /// `1` for legacy probes, `2` for thin probes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub protocol: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub version: Option<String>,
    /// `active`, `probation` or `disabled`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub standing: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Overall {
    pub status: Status,
    pub message: String,
    pub updated_at: i64,
    pub components: Vec<ComponentStatus>,
    pub probes: Vec<Probe>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "ts", ts(optional, as = "Option<Vec<OnlinePoint>>"))]
    pub online: Vec<OnlinePoint>,
}

/// An aggregated count for one emoji over the active window.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ReactionCount {
    pub emoji_id: i64,
    pub count: i64,
    pub mine: bool,
}
