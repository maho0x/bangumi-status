//! Pure monitoring logic: no IO, no clocks. Everything takes `now` explicitly
//! so the live aggregator, the replay tool and the tests run the exact same
//! code over the same inputs.
//!
//! - [`target`]: the registry of monitored components and body signatures.
//! - [`evidence`]: turns a v1 result or a v2 observation into classified
//!   [`evidence::Evidence`].
//! - [`engine`]: per-component quorum, credential health and the incident
//!   state machine with hysteresis.
//! - [`uptime`]: the 30-day strip, time-weighted from incident windows.

pub mod compat;
pub mod cst;
pub mod engine;
pub mod evidence;
pub mod notify;
pub mod region;
pub mod target;
pub mod uptime;

/// Minimum number of agreeing probes needed among `n`: `ceil(2/3 · n)`, at
/// least 2. Unchanged from the Go aggregator.
pub fn quorum(n: u32) -> u32 {
    ((n * 2).div_ceil(3)).max(2)
}

#[cfg(test)]
mod tests {
    #[test]
    #[allow(clippy::manual_div_ceil)] // spelled exactly as the Go code
    fn quorum_matches_go() {
        // Go: max((n*2+2)/3, 2)
        for n in 0..50u32 {
            assert_eq!(super::quorum(n), ((n * 2 + 2) / 3).max(2), "n={n}");
        }
    }
}
