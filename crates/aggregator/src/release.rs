//! The newest signed probe release, offered to probes in their plan.
//!
//! The manifest (`bgs-tools sign-release` output) is fetched from
//! `PROBE_RELEASE_URL`. The aggregator cannot sign anything: probes verify
//! every binary against the release key compiled into them.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bgs_proto::v2::Release;

use crate::http::App;

const EVERY: Duration = Duration::from_secs(600);

pub async fn run(app: Arc<App>, url: String, client: reqwest::Client) {
    let mut tick = tokio::time::interval(EVERY);
    loop {
        tick.tick().await;
        match fetch(&client, &url).await {
            Ok(r) => {
                let mut cur = app.release.write().expect("release lock");
                if cur.as_ref().map(|c| &c.version) != Some(&r.version) {
                    tracing::info!(version = r.version, assets = r.assets.len(), "probe release published");
                }
                *cur = Some(r);
            }
            Err(err) => tracing::warn!(err = format!("{err:#}"), "probe release manifest"),
        }
    }
}

async fn fetch(client: &reqwest::Client, url: &str) -> Result<Release> {
    let r: Release = client.get(url).send().await?.error_for_status()?.json().await.context("decode manifest")?;
    validate(&r)?;
    Ok(r)
}

pub fn validate(r: &Release) -> Result<()> {
    semver::Version::parse(&r.version).with_context(|| format!("bad version {:?}", r.version))?;
    if r.assets.is_empty() {
        bail!("release {} has no assets", r.version);
    }
    for a in &r.assets {
        // Integrity comes from the signature; plain http is allowed only
        // for local testing.
        let local = a.url.starts_with("http://127.0.0.1") || a.url.starts_with("http://localhost");
        if !a.url.starts_with("https://") && !local {
            bail!("asset {} is not served over https", a.target);
        }
        if a.sha256.len() != 64 || hex::decode(&a.sha256).is_err() {
            bail!("asset {} has a malformed sha256", a.target);
        }
        if !a.minisig.contains("trusted comment: ") {
            bail!("asset {} has no minisign signature", a.target);
        }
    }
    Ok(())
}
