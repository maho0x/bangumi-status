//! SnowLuma's OneBot v11 API: posting to a QQ group over HTTP, answering
//! mentions from its WebSocket event stream, and watching its health.
//!
//! The aggregator reaches SnowLuma through a private SSH tunnel; errors never
//! include the endpoint.

use std::sync::Arc;
use std::time::Duration;

use bgs_core::notify::format;
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use super::{ADMIN, Notifier, ONEBOT, Sent, Transport};
use crate::status::StatusService;
use crate::store::{NewMessage, Store};

pub struct OneBot {
    http: reqwest::Client,
    endpoint: String,
    token: String,
    group_id: Option<i64>,
}

#[derive(Debug)]
pub enum CallError {
    Unsent,
    Failed(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Unsent => f.write_str("onebot: HTTP request failed (check SSH tunnel and SnowLuma)"),
            CallError::Failed(e) => f.write_str(e),
        }
    }
}

impl OneBot {
    pub fn new(http: reqwest::Client, endpoint: &str, token: String, group_id: Option<i64>) -> Self {
        Self { http, endpoint: endpoint.trim_end_matches('/').into(), token, group_id }
    }

    pub async fn call(&self, action: &str, body: &Value) -> Result<Value, CallError> {
        let resp = self
            .http
            .post(format!("{}/{action}", self.endpoint))
            .bearer_auth(&self.token)
            .json(body)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| {
                if e.is_connect() { CallError::Unsent } else { CallError::Failed("onebot: HTTP request failed".into()) }
            })?;
        if !resp.status().is_success() {
            return Err(CallError::Failed(format!("onebot: HTTP {}", resp.status().as_u16())));
        }
        let raw = resp.bytes().await.map_err(|_| CallError::Failed("onebot: malformed response".into()))?;
        let v: Value = serde_json::from_slice(&raw[..raw.len().min(1 << 20)])
            .map_err(|_| CallError::Failed("onebot: malformed response".into()))?;
        let Some(code) = v.get("retcode").and_then(Value::as_i64) else {
            return Err(CallError::Failed("onebot: missing retcode".into()));
        };
        let status = v.get("status").and_then(Value::as_str).unwrap_or_default();
        if code != 0 || status != "ok" {
            return Err(CallError::Failed(format!("onebot: API failed (status {status:?}, retcode {code})")));
        }
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    /// `Ok` when the account is online, reports itself good, and can see the
    /// configured group (SnowLuma can claim online and good while its QQ
    /// connection cannot fetch contacts).
    pub async fn health(&self) -> Result<(), String> {
        let st = self.call("get_status", &json!({})).await.map_err(|e| e.to_string())?;
        if st["online"] != true || st["good"] != true {
            return Err("QQ 账号离线或收发链路异常".into());
        }
        if let Some(g) = self.group_id {
            let info = self
                .call("get_group_info", &json!({ "group_id": g, "no_cache": true }))
                .await
                .map_err(|e| e.to_string())?;
            if info["group_id"].as_i64() != Some(g) {
                return Err("onebot: target group unavailable".into());
            }
        }
        Ok(())
    }
}

impl Transport for OneBot {
    // A timed-out send may still be delivered: never risk a duplicate.
    const RETRY_INTERRUPTED: bool = false;

    async fn send(&self, _to: Option<&str>, text: &str, reply_to: Option<&str>) -> Sent {
        let Some(group) = self.group_id else { return Sent::Failed("ONEBOT_GROUP_ID is not configured".into()) };
        let mut message = Vec::new();
        if let Some(r) = reply_to {
            message.push(json!({ "type": "reply", "data": { "id": r } }));
        }
        message.push(json!({ "type": "text", "data": { "text": text } }));
        match self.call("send_group_msg", &json!({ "group_id": group, "message": message })).await {
            Ok(data) => match &data["message_id"] {
                Value::Number(n) => Sent::Ok(n.to_string()),
                Value::String(s) if !s.is_empty() => Sent::Ok(s.clone()),
                _ => Sent::Failed("onebot: no message_id".into()),
            },
            Err(CallError::Unsent) => Sent::Retry(CallError::Unsent.to_string(), None),
            Err(e) => Sent::Failed(e.to_string()),
        }
    }
}

// --- Health -----------------------------------------------------------------

/// Consecutive observations before the health verdict flips.
const CONFIRMATIONS: u32 = 2;
const ALERTED_KEY: &str = "onebot_health_alerted";

/// Debounced health: two bad checks raise one notice, two good checks after
/// that clear it.
#[derive(Debug, Default, PartialEq)]
pub struct Health {
    bad: u32,
    good: u32,
    pub alerted: bool,
}

impl Health {
    /// Feeds one check; returns a notice to send, if any.
    pub fn observe(&mut self, r: Result<(), String>) -> Option<String> {
        match r {
            Err(reason) => {
                self.good = 0;
                self.bad = (self.bad + 1).min(CONFIRMATIONS);
                if self.bad < CONFIRMATIONS || self.alerted {
                    return None;
                }
                self.alerted = true;
                Some(format!("SnowLuma 告警：{reason}。QQ 群通知可能无法送达，请检查 QQ 登录和 SSH 隧道。"))
            }
            Ok(()) => {
                self.bad = 0;
                self.good = (self.good + 1).min(CONFIRMATIONS);
                if !self.alerted || self.good < CONFIRMATIONS {
                    return None;
                }
                self.alerted = false;
                Some("SnowLuma 已恢复：QQ 账号在线，收发链路正常。".into())
            }
        }
    }
}

/// Checks SnowLuma every minute and tells the admin chat when it breaks and
/// recovers.
pub async fn watch_health(bot: Arc<OneBot>, store: Store, notifier: Arc<Notifier>) {
    let mut h = Health {
        alerted: store.get_config(ALERTED_KEY).await.ok().flatten().as_deref() == Some("1"),
        ..Default::default()
    };
    let mut tick = tokio::time::interval(Duration::from_secs(60));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let r = bot.health().await;
        if let Err(reason) = &r {
            tracing::warn!(reason, "onebot unhealthy");
        }
        let Some(text) = h.observe(r) else { continue };
        let key = format!("onebot_health:{}", crate::now());
        if let Err(err) = notifier.enqueue(NewMessage::text(ADMIN, text).dedupe(key)).await {
            tracing::warn!(%err, "queue onebot health notice");
        }
        if let Err(err) = store.set_config(ALERTED_KEY, if h.alerted { "1" } else { "0" }).await {
            tracing::warn!(%err, "save onebot health state");
        }
    }
}

// --- Mentions ----------------------------------------------------------------

/// The message id of a group message that mentions the bot in `group`.
pub fn mention(ev: &Value, group: i64) -> Option<i64> {
    let self_id = ev["self_id"].as_i64().filter(|id| *id != 0)?;
    let is_mention = ev["post_type"] == "message"
        && ev["message_type"] == "group"
        && ev["group_id"].as_i64() == Some(group)
        && ev["user_id"].as_i64() != Some(self_id)
        && ev["message"].as_array().is_some_and(|parts| {
            parts.iter().any(|p| {
                p["type"] == "at"
                    && match &p["data"]["qq"] {
                        Value::String(s) => *s == self_id.to_string(),
                        Value::Number(n) => n.as_i64() == Some(self_id),
                        _ => false,
                    }
            })
        });
    if is_mention { ev["message_id"].as_i64() } else { None }
}

/// Follows SnowLuma's event stream and answers every mention in the group
/// with the current status. Reconnects forever.
pub async fn mentions(
    ws_url: String,
    token: String,
    group: i64,
    notifier: Arc<Notifier>,
    status: Arc<StatusService>,
    page_url: String,
) {
    loop {
        match listen(&ws_url, &token, group, &notifier, &status, &page_url).await {
            Ok(()) => tracing::warn!("onebot event stream closed"),
            // The URL is never logged; errors from the handshake can carry it.
            Err(_) => tracing::warn!("onebot event stream connection failed"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn listen(
    ws_url: &str,
    token: &str,
    group: i64,
    notifier: &Notifier,
    status: &StatusService,
    page_url: &str,
) -> anyhow::Result<()> {
    let mut req = ws_url.into_client_request()?;
    req.headers_mut().insert("authorization", format!("Bearer {token}").parse()?);
    let (mut ws, _) = tokio::time::timeout(Duration::from_secs(15), tokio_tungstenite::connect_async(req)).await??;
    tracing::info!("onebot event stream connected");
    while let Some(msg) = ws.next().await {
        let text = match msg? {
            Message::Text(t) => t,
            Message::Close(_) => break,
            _ => continue,
        };
        let Ok(ev) = serde_json::from_str::<Value>(&text) else { continue };
        let Some(id) = mention(&ev, group) else { continue };
        let reply = format::mention_status(status.get().as_deref(), crate::now(), page_url);
        let m = NewMessage { reply_ext: Some(id.to_string()), ..NewMessage::text(ONEBOT, reply) }
            .dedupe(format!("mention:{id}"));
        match notifier.enqueue(m).await {
            Ok(Some(_)) => tracing::info!("status reply queued"),
            Ok(None) => {}
            Err(err) => tracing::warn!(%err, "queue status reply"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_is_debounced_and_deduplicated() {
        let mut h = Health::default();
        assert_eq!(h.observe(Err("x".into())), None);
        assert!(h.observe(Err("x".into())).unwrap().starts_with("SnowLuma 告警：x"));
        assert_eq!(h.observe(Err("x".into())), None, "one notice per outage");
        assert_eq!(h.observe(Ok(())), None);
        assert_eq!(h.observe(Err("x".into())), None, "a blip does not re-alert");
        assert_eq!(h.observe(Ok(())), None);
        assert!(h.observe(Ok(())).unwrap().starts_with("SnowLuma 已恢复"));
        assert_eq!(h.observe(Ok(())), None);
    }

    #[test]
    fn mentions_match_the_node_script() {
        let ev = |qq: Value, user: i64, group: i64| {
            json!({
                "post_type": "message", "message_type": "group", "group_id": group, "self_id": 10,
                "user_id": user, "message_id": 77,
                "message": [{"type": "text", "data": {"text": "hi "}}, {"type": "at", "data": {"qq": qq}}],
            })
        };
        assert_eq!(mention(&ev(json!("10"), 5, 1), 1), Some(77));
        assert_eq!(mention(&ev(json!(10), 5, 1), 1), Some(77));
        assert_eq!(mention(&ev(json!("11"), 5, 1), 1), None, "someone else mentioned");
        assert_eq!(mention(&ev(json!("10"), 10, 1), 1), None, "the bot itself");
        assert_eq!(mention(&ev(json!("10"), 5, 2), 1), None, "another group");
        assert_eq!(mention(&json!({"post_type": "notice"}), 1), None);
    }
}
