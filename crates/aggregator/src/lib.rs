//! The Bangumi Status aggregator: probe ingest, the status engine loop, the
//! public API and notifications. `main.rs` only wires these together.

pub mod auth;
pub mod cache;
pub mod config;
pub mod console;
pub mod http;
pub mod monitor;
pub mod net;
pub mod notify;
pub mod release;
pub mod status;
pub mod store;
pub mod wiki;

/// Wall-clock unix seconds.
pub fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}
