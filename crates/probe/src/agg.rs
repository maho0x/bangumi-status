//! Talking to the aggregator.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use bgs_proto::v1;
use bgs_proto::v2::{Plan, Report, ReportAck};
use reqwest::StatusCode;

pub struct Aggregator {
    client: reqwest::Client,
    base: String,
    token: String,
    /// `PROBE_ID`, when set. A console-issued token needs none.
    probe: Option<String>,
}

/// An endpoint that does not exist means the aggregator predates v2.
pub enum Reply<T> {
    Ok(T),
    NoV2,
    /// 401/403: the token is unknown, revoked, or not this probe's.
    Rejected(String),
}

impl Aggregator {
    pub fn new(base: String, token: String, probe: Option<String>) -> Result<Self> {
        let client = crate::http_client(Duration::from_secs(10), false)?;
        Ok(Self { client, base, token, probe })
    }

    pub async fn plan(&self) -> Result<Reply<Plan>> {
        let mut req = self.client.get(format!("{}/api/v2/probe/plan", self.base));
        if let Some(p) = &self.probe {
            req = req.query(&[("probe", p)]);
        }
        let res = req.bearer_auth(&self.token).timeout(Duration::from_secs(20)).send().await.context("fetch plan")?;
        match res.status() {
            StatusCode::NOT_FOUND => Ok(Reply::NoV2),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Ok(Reply::Rejected(body_text(res).await)),
            s if s.is_success() => Ok(Reply::Ok(res.json().await.context("decode plan")?)),
            s => bail!("plan: {s}: {}", body_text(res).await),
        }
    }

    pub async fn report(&self, r: &Report) -> Result<Reply<ReportAck>> {
        let res = self
            .client
            .post(format!("{}/api/v2/probe/report", self.base))
            .bearer_auth(&self.token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(r)?)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .context("send report")?;
        match res.status() {
            StatusCode::NOT_FOUND => Ok(Reply::NoV2),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Ok(Reply::Rejected(body_text(res).await)),
            s if s.is_success() => Ok(Reply::Ok(res.json().await.context("decode report ack")?)),
            s => bail!("report: {s}: {}", body_text(res).await),
        }
    }

    pub async fn ingest(&self, p: &v1::IngestPayload) -> Result<()> {
        let res = self
            .client
            .post(format!("{}/api/ingest", self.base))
            .bearer_auth(&self.token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(p)?)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .context("send ingest")?;
        if !res.status().is_success() {
            bail!("ingest: {}: {}", res.status(), body_text(res).await);
        }
        Ok(())
    }
}

async fn body_text(res: reqwest::Response) -> String {
    let s = res.text().await.unwrap_or_default();
    s.trim_end().chars().take(300).collect()
}
