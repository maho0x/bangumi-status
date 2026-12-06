//! Probe configuration. Every variable the Go probe read keeps its name and
//! meaning, so swapping the binary needs no other change.

use std::time::Duration;

use anyhow::{Result, bail};
use bgs_core::{compat, region};
use clap::Parser;

#[derive(Parser, Debug)]
#[command(version = crate::VERSION, about = "Bangumi Status probe: checks Bangumi from this host and reports to the aggregator")]
pub struct Args {
    /// Override the check interval the aggregator asks for (e.g. 60s).
    #[arg(long, value_parser = parse_interval)]
    pub interval: Option<Duration>,
    /// Check only authenticated access to the main sites, one request per
    /// second.
    #[arg(long)]
    pub main_auth_only: bool,
    /// Run a single round, print what would be reported, and exit.
    #[arg(long)]
    pub once: bool,
}

fn parse_interval(s: &str) -> Result<Duration, String> {
    match compat::go_duration(s) {
        Some(d) if d >= Duration::from_secs(10) => Ok(d),
        _ => Err(format!("invalid interval {s:?} (want e.g. 60s, at least 10s)")),
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub id: String,
    pub region: String,
    /// Aggregator base URL, e.g. `https://bgm-status.ry.mk`.
    pub base_url: String,
    pub token: String,
    pub user_agent: String,
    pub cookie: Option<String>,
    pub api_token: Option<String>,
    pub auto_update: bool,
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let mut missing = Vec::new();
        let mut req = |name: &'static str| {
            var(name).unwrap_or_else(|| {
                missing.push(name);
                String::new()
            })
        };
        let id = req("PROBE_ID");
        let raw_region = req("REGION");
        let agg_url = req("AGG_URL");
        let token = var("PROBE_TOKEN").or_else(|| var("INGEST_SECRET")).unwrap_or_default();
        if token.is_empty() {
            missing.push("PROBE_TOKEN (or INGEST_SECRET)");
        }
        if !missing.is_empty() {
            bail!("env {} is required", missing.join(", "));
        }
        let Some(region) = region::normalize(&raw_region) else {
            bail!("REGION {raw_region:?} is not a valid ISO 3166-1 alpha-2 country code (e.g. jp, cn, us, de, sg)");
        };
        let cookie = var("BGM_COOKIE").or_else(|| {
            let raw = var("BGM_COOKIE_JSON")?;
            compat::cookie_from_json(&raw).unwrap_or_else(|err| {
                tracing::warn!(%err, "ignoring invalid BGM_COOKIE_JSON");
                None
            })
        });
        Ok(Self {
            id,
            region,
            base_url: base_url(&agg_url)?,
            token,
            user_agent: var("BGM_USER_AGENT").unwrap_or_else(|| format!("bangumi-status-probe/{}", crate::VERSION)),
            cookie,
            api_token: var("BGM_API_TOKEN"),
            auto_update: !matches!(var("AUTO_UPDATE").as_deref(), Some("0" | "false" | "no" | "off")),
        })
    }
}

/// `AGG_URL` historically pointed at the ingest endpoint itself; accept that
/// or a bare base URL.
pub fn base_url(agg_url: &str) -> Result<String> {
    let u = agg_url.trim().trim_end_matches('/');
    if !(u.starts_with("https://") || u.starts_with("http://")) {
        bail!("AGG_URL must be an http(s) URL, got {agg_url:?}");
    }
    Ok(u.strip_suffix("/api/ingest").unwrap_or(u).to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn base_urls() {
        assert_eq!(super::base_url("https://x.example/api/ingest").unwrap(), "https://x.example");
        assert_eq!(super::base_url("https://x.example/").unwrap(), "https://x.example");
        assert!(super::base_url("x.example").is_err());
    }
}
