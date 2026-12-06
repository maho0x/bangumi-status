//! The thin-probe protocol.
//!
//! A probe fetches its [`Plan`] from `GET /api/v2/probe/plan`, runs every
//! target, and reports raw facts with `POST /api/v2/probe/report`. Probes never
//! decide whether something is up or down: the aggregator classifies reports
//! with rules it can change without redeploying a single probe.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Kind;

/// Which Bangumi credential a check sends. Cookies never leave the probe host;
/// bearer tokens come from the probe's own env or, when the operator opts in,
/// from [`Plan::bearer`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Credential {
    #[default]
    None,
    Cookie,
    Bearer,
    /// The API token, falling back to the cookie.
    BearerOrCookie,
}

/// What the aggregator wants a probe to do.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    /// Changes whenever anything below changes; reports echo it back.
    pub rev: u64,
    pub interval_s: u32,
    pub targets: Vec<PlanTarget>,
    /// Body patterns, referenced by name from [`PlanTarget::signatures`].
    pub signatures: Vec<Signature>,
    /// Values to extract from bodies, referenced from [`PlanTarget::captures`].
    #[serde(default)]
    pub captures: Vec<Capture>,
    /// The newest signed probe release, for self-update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<Release>,
    /// A server-managed Bangumi OAuth access token, when the probe's operator
    /// opted in. Used for [`Credential::Bearer`] checks instead of the env token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer: Option<String>,
    /// The probe id the token stands for, so a probe configured with only a
    /// console-issued token learns who it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<String>,
    /// The region registered for that probe, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanTarget {
    pub domain: String,
    pub kind: Kind,
    pub url: String,
    #[serde(default)]
    pub credential: Credential,
    /// Send `Accept: application/json`.
    #[serde(default)]
    pub accept_json: bool,
    pub timeout_ms: u32,
    /// Signature names to test against a 2xx body (first 256 KiB).
    #[serde(default)]
    pub signatures: Vec<String>,
    /// Capture names to extract from a 2xx body.
    #[serde(default)]
    pub captures: Vec<String>,
}

/// A body pattern: every needle must occur, compared case-insensitively.
/// Deliberately not a regex: cheap, and safe to evaluate on any host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    pub name: String,
    pub all: Vec<String>,
}

impl Signature {
    /// Whether every needle occurs in `lower_body`, which must already be
    /// lowercased.
    pub fn matches(&self, lower_body: &str) -> bool {
        !self.all.is_empty() && self.all.iter().all(|n| lower_body.contains(&n.to_lowercase()))
    }
}

/// A value extracted from a body by the first capture group of `regex`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capture {
    pub name: String,
    pub regex: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    pub assets: Vec<ReleaseAsset>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseAsset {
    /// Rust target triple, e.g. `x86_64-unknown-linux-musl`.
    pub target: String,
    pub url: String,
    /// Lowercase hex SHA-256 of the binary.
    pub sha256: String,
    /// The minisign signature file's contents, verified against the public key
    /// compiled into the probe. The aggregator cannot forge it.
    pub minisig: String,
}

/// `POST /api/v2/probe/report` body.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub probe: String,
    /// ISO 3166-1 alpha-2, lowercase.
    pub region: String,
    /// The probe's own version.
    pub version: String,
    /// Rust target triple the probe was built for.
    #[serde(default)]
    pub target: String,
    /// The plan revision these results were produced under.
    pub plan_rev: u64,
    pub results: Vec<Observation>,
}

/// Raw facts about one check. Exactly one of `http` / `error` is set, except
/// that a body read failure after the status line sets both.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    pub domain: String,
    pub kind: Kind,
    /// Unix seconds at which the request started.
    pub ts: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<HttpFacts>,
    pub timing: Timing,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorFacts>,
    /// Names of the plan's signatures found in the body.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub captures: BTreeMap<String, String>,
    /// The credential actually attached to the request.
    #[serde(default)]
    pub credential: Credential,
    /// First 8 bytes of SHA-256 over that credential, hex. Lets the aggregator
    /// tell a replaced credential from a still-broken one without seeing it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cred_fp: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpFacts {
    pub code: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Bytes read from a 2xx body (capped at 256 KiB); 0 otherwise.
    #[serde(default)]
    pub body_len: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timing {
    /// Time to the response status line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttfb_ms: Option<u32>,
    pub total_ms: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    Dns,
    Connect,
    Tls,
    Timeout,
    Reset,
    Http2,
    /// The status line arrived but reading the body failed.
    Body,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorFacts {
    pub class: ErrorClass,
    pub msg: String,
}

/// `POST /api/v2/probe/report` response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportAck {
    pub accepted: u32,
    /// The current plan revision; a probe holding an older one refetches.
    pub plan_rev: u64,
}
