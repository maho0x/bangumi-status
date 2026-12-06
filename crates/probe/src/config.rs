//! Probe configuration. Every variable the Go probe read keeps its name and
//! meaning, so swapping the binary needs no other change.

use std::time::Duration;

use anyhow::{Result, bail};
use bgs_core::{compat, region};
use bgs_proto::{DEFAULT_AGG_URL, PROBE_TOKEN_PREFIX};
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
    /// `PROBE_ID`. Optional with a console-issued token: the plan names it.
    pub id: Option<String>,
    /// `REGION`. Optional with a console-issued token: the plan carries the
    /// region chosen in the console. When set it wins, so it can correct one.
    pub region: Option<String>,
    /// Aggregator base URL, e.g. `https://bgm-status.ry.mk`.
    pub base_url: String,
    pub token: String,
    pub user_agent: String,
    pub cookie: Option<String>,
    pub api_token: Option<String>,
    pub auto_update: bool,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Reads the configuration through `get`; blank values count as unset.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let var = |name: &str| get(name).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let token = var("PROBE_TOKEN").or_else(|| var("INGEST_SECRET")).unwrap_or_default();
        if token.is_empty() {
            bail!("env PROBE_TOKEN is required (issue one at {DEFAULT_AGG_URL}/console)");
        }
        let id = var("PROBE_ID");
        let raw_region = var("REGION");
        // Legacy shared and prefix tokens stand for no particular probe, so
        // the aggregator cannot tell such a probe who it is.
        if !token.starts_with(PROBE_TOKEN_PREFIX) {
            let missing: Vec<_> = [("PROBE_ID", &id), ("REGION", &raw_region)]
                .iter()
                .filter(|(_, v)| v.is_none())
                .map(|(n, _)| *n)
                .collect();
            if !missing.is_empty() {
                let verb = if missing.len() > 1 { "are" } else { "is" };
                bail!(
                    "env {} {verb} required with a legacy token (console tokens start with {PROBE_TOKEN_PREFIX})",
                    missing.join(", ")
                );
            }
        }
        let region = match raw_region {
            Some(r) => match region::normalize(&r) {
                Some(code) => Some(code),
                None => bail!("REGION {r:?} is not a valid ISO 3166-1 alpha-2 country code (e.g. jp, cn, us, de, sg)"),
            },
            None => None,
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
            base_url: base_url(var("AGG_URL").as_deref().unwrap_or(DEFAULT_AGG_URL))?,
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
    use super::Config;

    fn config(vars: &[(&str, &str)]) -> anyhow::Result<Config> {
        let vars: Vec<(String, String)> = vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Config::from_lookup(|name| vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()))
    }

    #[test]
    fn a_console_token_is_enough() {
        let c = config(&[("PROBE_TOKEN", "bgsp_abc")]).unwrap();
        assert_eq!((c.id, c.region), (None, None));
        assert_eq!(c.base_url, bgs_proto::DEFAULT_AGG_URL);
        assert!(c.auto_update && c.cookie.is_none() && c.api_token.is_none());

        let c = config(&[("PROBE_TOKEN", "bgsp_abc"), ("REGION", " JP "), ("AGG_URL", "https://x.example/api/ingest")])
            .unwrap();
        assert_eq!(c.region.as_deref(), Some("jp"));
        assert_eq!(c.base_url, "https://x.example");
    }

    #[test]
    fn legacy_tokens_need_an_id_and_region() {
        let err = config(&[("INGEST_SECRET", "shared")]).unwrap_err().to_string();
        assert!(err.contains("PROBE_ID, REGION"), "{err}");
        let err = config(&[("PROBE_TOKEN", "alice-secret"), ("PROBE_ID", "alice-x")]).unwrap_err().to_string();
        assert!(err.contains("REGION") && !err.contains("PROBE_ID"), "{err}");
        let c = config(&[("INGEST_SECRET", "shared"), ("PROBE_ID", "a-1"), ("REGION", "de")]).unwrap();
        assert_eq!((c.id.as_deref(), c.region.as_deref(), c.token.as_str()), (Some("a-1"), Some("de"), "shared"));
    }

    #[test]
    fn bad_or_missing_values_are_refused() {
        assert!(config(&[]).unwrap_err().to_string().contains("PROBE_TOKEN"));
        assert!(config(&[("PROBE_TOKEN", "  ")]).is_err(), "blank is unset");
        assert!(config(&[("PROBE_TOKEN", "bgsp_abc"), ("REGION", "eu")]).is_err());
        assert!(config(&[("PROBE_TOKEN", "bgsp_abc"), ("AGG_URL", "x.example")]).is_err());
    }

    #[test]
    fn base_urls() {
        assert_eq!(super::base_url("https://x.example/api/ingest").unwrap(), "https://x.example");
        assert_eq!(super::base_url("https://x.example/").unwrap(), "https://x.example");
        assert!(super::base_url("x.example").is_err());
    }
}
