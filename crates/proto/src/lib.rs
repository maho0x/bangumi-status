//! Wire formats shared by the probe, the aggregator and the frontend.
//!
//! - [`v1`]: the legacy probe protocol (`POST /api/ingest`). Frozen: deployed Go
//!   probes keep speaking it.
//! - [`v2`]: the thin-probe protocol. Probes fetch a [`v2::Plan`] and report raw
//!   facts; the aggregator does all classification.
//! - [`api`]: public JSON API responses, mirrored to TypeScript with ts-rs.
//! - [`console`]: the operator console's API, likewise mirrored.

pub mod api;
pub mod console;
pub mod v1;
pub mod v2;

mod status;
pub use status::{Kind, Status};

/// The public aggregator: where a probe reports when `AGG_URL` is unset.
pub const DEFAULT_AGG_URL: &str = "https://bgm-status.ry.mk";

/// Prefix of console-issued per-probe tokens. Such a token names exactly one
/// probe, so a probe holding one can learn its id and region from its plan.
pub const PROBE_TOKEN_PREFIX: &str = "bgsp_";

#[cfg(feature = "ts")]
pub use ts_rs;
