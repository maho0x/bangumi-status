//! The official QQ bot: posts to one group, and answers the open platform's
//! webhook (only to validate the URL and log `group_openid` values, so the
//! operator can find the one to configure).

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::{Sent, Transport};
use crate::http::App;
use crate::net::describe;

const API_BASE: &str = "https://api.bot.qq.com";
/// Renew this long before the access token expires; the platform only issues
/// a new one inside the old one's last minute.
const TOKEN_MARGIN: Duration = Duration::from_secs(60);

pub struct Official {
    http: reqwest::Client,
    base: String,
    app_id: String,
    secret: String,
    group_openid: String,
    token: Mutex<Option<(String, Instant)>>,
}

/// An open platform failure. Failures can arrive with HTTP 200, so the body
/// codes count as much as the status.
#[derive(Debug)]
enum CallError {
    Api { status: u16, code: i64, message: String },
    Unsent(String),
    Unknown(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Api { status, code, message } => write!(f, "http {status}, code {code}: {message}"),
            CallError::Unsent(e) | CallError::Unknown(e) => f.write_str(e),
        }
    }
}

impl Official {
    pub fn new(http: reqwest::Client, app_id: String, secret: String, group_openid: String) -> Self {
        Self { http, base: API_BASE.into(), app_id, secret, group_openid, token: Mutex::new(None) }
    }

    /// Points the client at a fake API (tests).
    pub fn with_base(mut self, base: &str) -> Self {
        self.base = base.trim_end_matches('/').into();
        self
    }

    async fn post(&self, url: &str, token: Option<&str>, body: &Value) -> Result<Value, CallError> {
        let mut req = self.http.post(url).json(body).timeout(Duration::from_secs(10));
        if let Some(t) = token {
            req = req.header("Authorization", format!("QQBot {t}"));
        }
        let resp = req.send().await.map_err(|e| {
            if e.is_connect() { CallError::Unsent(describe(e)) } else { CallError::Unknown(describe(e)) }
        })?;
        let status = resp.status().as_u16();
        let raw = resp.bytes().await.map_err(|e| CallError::Unknown(describe(e)))?;
        let v: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        let code = v
            .get("err_code")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .max(v.get("code").and_then(Value::as_i64).unwrap_or(0));
        if !(200..300).contains(&status) || code != 0 {
            let message = match v.get("message").and_then(Value::as_str) {
                Some(m) => m.to_string(),
                None => String::from_utf8_lossy(&raw[..raw.len().min(200)]).into_owned(),
            };
            return Err(CallError::Api { status, code, message });
        }
        Ok(v)
    }

    async fn access_token(&self) -> Result<String, CallError> {
        let mut cached = self.token.lock().await;
        if let Some((t, exp)) = cached.as_ref()
            && exp.saturating_duration_since(Instant::now()) > TOKEN_MARGIN
        {
            return Ok(t.clone());
        }
        let v = self
            .post(
                &format!("{}/app/getAppAccessToken", self.base),
                None,
                &json!({ "appId": self.app_id, "clientSecret": self.secret }),
            )
            .await?;
        // Documented as a number, served as a string.
        let secs = match &v["expires_in"] {
            Value::String(s) => s.parse::<u64>().ok(),
            n => n.as_u64(),
        };
        let token = v["access_token"].as_str().filter(|t| !t.is_empty());
        let (Some(token), Some(secs)) = (token, secs) else {
            return Err(CallError::Unknown("access token: malformed response".into()));
        };
        *cached = Some((token.to_string(), Instant::now() + Duration::from_secs(secs)));
        Ok(token.to_string())
    }

    async fn send_once(&self, text: &str, reply_to: Option<&str>) -> Result<String, CallError> {
        let token = self.access_token().await?;
        let mut body = json!({ "msg_type": 0, "content": text });
        if let Some(r) = reply_to {
            body["message_reference"] = json!({ "message_id": r });
        }
        let url = format!("{}/v2/groups/{}/messages", self.base, urlencode(&self.group_openid));
        match self.post(&url, Some(&token), &body).await {
            Ok(v) => Ok(v["ext_info"]["ref_idx"].as_str().unwrap_or_default().to_string()),
            Err(e) => {
                if matches!(e, CallError::Api { status: 401, .. }) {
                    *self.token.lock().await = None;
                }
                Err(e)
            }
        }
    }
}

impl Transport for Official {
    const RETRY_INTERRUPTED: bool = false;

    /// A 401 is retried once with a fresh token, and a rejected quote is
    /// resent unquoted, so neither a revoked token nor a stale reference costs
    /// an alert. Transport errors are not retried: the message may be out.
    async fn send(&self, _to: Option<&str>, text: &str, reply_to: Option<&str>) -> Sent {
        let mut r = self.send_once(text, reply_to).await;
        if let Err(CallError::Api { status, .. }) = &r {
            if *status == 401 {
                r = self.send_once(text, reply_to).await;
            } else if reply_to.is_some() {
                tracing::warn!(err = %r.as_ref().unwrap_err(), "qq send with reference failed, retrying without");
                r = self.send_once(text, None).await;
            }
        }
        match r {
            Ok(id) => Sent::Ok(id),
            Err(e @ CallError::Unsent(_)) => Sent::Retry(e.to_string(), None),
            Err(e) => Sent::Failed(e.to_string()),
        }
    }
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

// --- Webhook ----------------------------------------------------------------

const OP_DISPATCH: i64 = 0;
const OP_VALIDATE: i64 = 13;

/// The bot's Ed25519 key: the secret, repeated to fill a seed and truncated.
pub fn signing_key(secret: &str) -> SigningKey {
    let mut seed = secret.to_string();
    while seed.len() < 32 {
        seed.push_str(secret);
    }
    let bytes: [u8; 32] = seed.as_bytes()[..32].try_into().expect("32 bytes");
    SigningKey::from_bytes(&bytes)
}

#[derive(Deserialize)]
struct Payload {
    op: i64,
    #[serde(default)]
    d: Value,
    #[serde(default)]
    t: String,
}

/// `POST /api/qqbot/callback`, mounted when `QQ_BOT_SECRET` is set.
pub async fn callback(State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let Some(secret) = app.cfg.qq_app_secret.as_deref() else { return StatusCode::NOT_FOUND.into_response() };
    if body.len() > 64 << 10 {
        return (StatusCode::BAD_REQUEST, "bad body").into_response();
    }
    let Ok(p) = serde_json::from_slice::<Payload>(&body) else {
        return (StatusCode::BAD_REQUEST, "bad json").into_response();
    };
    let key = signing_key(secret);
    match p.op {
        OP_VALIDATE => {
            let plain = p.d["plain_token"].as_str().unwrap_or_default();
            let ts = p.d["event_ts"].as_str().unwrap_or_default();
            if plain.is_empty() {
                return (StatusCode::BAD_REQUEST, "bad validation payload").into_response();
            }
            let sig = hex::encode(key.sign(format!("{ts}{plain}").as_bytes()).to_bytes());
            tracing::info!("qq: callback URL validated");
            axum::Json(json!({ "plain_token": plain, "signature": sig })).into_response()
        }
        OP_DISPATCH => {
            if !verify(&key.verifying_key(), &headers, &body) {
                return (StatusCode::UNAUTHORIZED, "bad signature").into_response();
            }
            log_event(&p.t, &p.d, app.cfg.qq_group_openid.as_deref().unwrap_or_default());
            ([("content-type", "application/json")], r#"{"op":12,"d":0}"#).into_response()
        }
        _ => (StatusCode::BAD_REQUEST, "unsupported op").into_response(),
    }
}

/// Checks the platform's signature over timestamp + body.
fn verify(key: &VerifyingKey, headers: &HeaderMap, body: &[u8]) -> bool {
    let h = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let (Ok(sig), ts) = (hex::decode(h("x-signature-ed25519")), h("x-signature-timestamp")) else { return false };
    let Ok(sig) = Signature::from_slice(&sig) else { return false };
    if ts.is_empty() {
        return false;
    }
    let mut msg = ts.as_bytes().to_vec();
    msg.extend_from_slice(body);
    key.verify(&msg, &sig).is_ok()
}

fn log_event(event: &str, d: &Value, configured: &str) {
    let Some(openid) = d["group_openid"].as_str().filter(|s| !s.is_empty()) else {
        tracing::info!(event, "qq: callback event");
        return;
    };
    let matches = openid == configured;
    if matches && (event == "GROUP_DEL_ROBOT" || event == "GROUP_MSG_REJECT") {
        tracing::warn!(
            event,
            group_openid = openid,
            "qq: configured group stopped accepting bot messages; alerts will fail"
        );
        return;
    }
    tracing::info!(event, group_openid = openid, configured = matches, "qq: group event");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhook_signatures_round_trip() {
        let key = signing_key("abc");
        let body = br#"{"op":0,"d":{},"t":"X"}"#;
        let mut msg = b"1700000000".to_vec();
        msg.extend_from_slice(body);
        let mut headers = HeaderMap::new();
        headers.insert("x-signature-ed25519", hex::encode(key.sign(&msg).to_bytes()).parse().unwrap());
        headers.insert("x-signature-timestamp", "1700000000".parse().unwrap());
        assert!(verify(&key.verifying_key(), &headers, body));
        assert!(!verify(&key.verifying_key(), &headers, b"tampered"));
        headers.remove("x-signature-timestamp");
        assert!(!verify(&key.verifying_key(), &headers, body));
        // Seeds repeat short secrets to 32 bytes.
        assert_eq!(signing_key("abc").to_bytes(), signing_key("abcabcabcabcabcabcabcabcabcabcab").to_bytes());
    }

    #[test]
    fn group_ids_are_path_escaped() {
        assert_eq!(urlencode("AB/c d"), "AB%2Fc%20d");
    }
}
