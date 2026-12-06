//! "Sign in with Bangumi": the OAuth 2.0 authorization-code flow
//! (https://github.com/bangumi/api/blob/master/docs-raw/How-to-Auth.md).
//! Access tokens last a week; refreshing returns a new refresh token too.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::net::describe;

const AUTHORIZE_URL: &str = "https://bgm.tv/oauth/authorize";
const TOKEN_URL: &str = "https://bgm.tv/oauth/access_token";
const ME_URL: &str = "https://api.bgm.tv/v0/me";

pub struct OAuth {
    http: reqwest::Client,
    client_id: String,
    client_secret: String,
    redirect_uri: String,
    token_url: String,
    me_url: String,
}

#[derive(Debug, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
}

#[derive(Debug, Deserialize)]
pub struct User {
    pub id: i64,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub nickname: String,
}

impl OAuth {
    /// `http` must send Bangumi's required descriptive User-Agent.
    pub fn new(http: reqwest::Client, client_id: String, client_secret: String, public_url: &str) -> Self {
        Self {
            http,
            client_id,
            client_secret,
            redirect_uri: format!("{public_url}/auth/bangumi/callback"),
            token_url: TOKEN_URL.into(),
            me_url: ME_URL.into(),
        }
    }

    /// Points the client at fake endpoints (tests).
    pub fn with_endpoints(mut self, token_url: &str, me_url: &str) -> Self {
        self.token_url = token_url.into();
        self.me_url = me_url.into();
        self
    }

    pub fn authorize_url(&self, state: &str) -> String {
        let q = [
            ("client_id", self.client_id.as_str()),
            ("response_type", "code"),
            ("redirect_uri", self.redirect_uri.as_str()),
            ("state", state),
        ];
        let query: Vec<String> = q.iter().map(|(k, v)| format!("{k}={}", urlencoding(v))).collect();
        format!("{AUTHORIZE_URL}?{}", query.join("&"))
    }

    pub async fn exchange(&self, code: &str) -> Result<Tokens> {
        self.token(&[("grant_type", "authorization_code"), ("code", code)]).await
    }

    pub async fn refresh(&self, refresh_token: &str) -> Result<Tokens> {
        self.token(&[("grant_type", "refresh_token"), ("refresh_token", refresh_token)]).await
    }

    async fn token(&self, grant: &[(&str, &str)]) -> Result<Tokens> {
        let mut form: Vec<(&str, &str)> = vec![
            ("client_id", &self.client_id),
            ("client_secret", &self.client_secret),
            ("redirect_uri", &self.redirect_uri),
        ];
        form.extend_from_slice(grant);
        let body: Vec<String> = form.iter().map(|(k, v)| format!("{k}={}", urlencoding(v))).collect();
        let resp = self
            .http
            .post(&self.token_url)
            .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(reqwest::header::ACCEPT, "application/json")
            .body(body.join("&"))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("token request: {}", describe(e)))?;
        let status = resp.status();
        let body = resp.text().await.map_err(|e| anyhow::anyhow!("token response: {}", describe(e)))?;
        if !status.is_success() {
            bail!("token endpoint answered {status}: {}", body.chars().take(200).collect::<String>());
        }
        let t: Tokens = serde_json::from_str(&body).context("token response")?;
        if t.access_token.is_empty() {
            bail!("token response without access_token");
        }
        Ok(t)
    }

    pub async fn me(&self, access_token: &str) -> Result<User> {
        let resp = self
            .http
            .get(&self.me_url)
            .bearer_auth(access_token)
            .header("accept", "application/json")
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("/v0/me: {}", describe(e)))?;
        if !resp.status().is_success() {
            bail!("/v0/me answered {}", resp.status());
        }
        resp.json().await.map_err(|e| anyhow::anyhow!("/v0/me: {}", describe(e)))
    }
}

/// Percent-encodes a query value.
pub fn urlencoding(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorize_url_carries_state_and_redirect() {
        let o = OAuth::new(crate::net::http_client("t", false).unwrap(), "bgm123".into(), "s".into(), "https://x.test");
        assert_eq!(
            o.authorize_url("abc"),
            "https://bgm.tv/oauth/authorize?client_id=bgm123&response_type=code&redirect_uri=https%3A%2F%2Fx.test%2Fauth%2Fbangumi%2Fcallback&state=abc"
        );
    }
}
