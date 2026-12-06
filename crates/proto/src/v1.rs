//! The legacy probe protocol. **Frozen**: field names, optionality and
//! semantics must match what deployed Go probes send to `POST /api/ingest`.

use serde::{Deserialize, Serialize};

use crate::{Kind, Status};

/// One probe observation, already classified by the probe.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Result {
    pub ts: i64,
    #[serde(default)]
    pub probe: String,
    #[serde(default)]
    pub region: String,
    pub domain: String,
    pub kind: Kind,
    pub status: Status,
    #[serde(rename = "latency_ms", default)]
    pub latency: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub http_code: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub err: String,
}

impl Result {
    /// Rejects malformed results and ones older than 1h or more than 5min in
    /// the future, relative to `now` (unix seconds).
    pub fn valid(&self, now: i64) -> bool {
        if self.probe.is_empty() || self.domain.is_empty() {
            return false;
        }
        // v1 probes only ever send these three.
        if !matches!(self.status, Status::Ok | Status::Degraded | Status::Down) {
            return false;
        }
        self.ts >= now - 3600 && self.ts <= now + 300
    }
}

/// The body a v1 probe POSTs to `/api/ingest`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IngestPayload {
    pub probe: String,
    pub region: String,
    #[serde(default)]
    pub results: Vec<Result>,
    /// bangumi.tv signed-in "online: N" badge.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub online_count: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub online_ts: i64,
}

fn is_zero(v: &i64) -> bool {
    *v == 0
}
