//! A minimal Telegram Bot API client.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Edited, Sent, Transport};
use crate::net::describe;

#[derive(Clone)]
pub struct Bot {
    http: reqwest::Client,
    token: String,
    base: String,
}

/// A failed Bot API call.
#[derive(Debug)]
pub enum CallError {
    /// The API answered with an error.
    Api { code: i64, description: String, retry_after: Option<u64> },
    /// The request never left (connection refused, DNS, TLS).
    Unsent(String),
    /// It may or may not have been processed (timeout, broken response).
    Unknown(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Api { code, description, .. } => write!(f, "{code} {description}"),
            CallError::Unsent(e) | CallError::Unknown(e) => f.write_str(e),
        }
    }
}

#[derive(Deserialize)]
struct Reply {
    ok: bool,
    #[serde(default)]
    result: Value,
    #[serde(default)]
    error_code: i64,
    #[serde(default)]
    description: String,
    #[serde(default)]
    parameters: Option<ReplyParameters>,
}

#[derive(Deserialize)]
struct ReplyParameters {
    retry_after: Option<u64>,
}

impl Bot {
    pub fn new(http: reqwest::Client, token: &str) -> Self {
        Self { http, token: token.into(), base: "https://api.telegram.org".into() }
    }

    /// Points the client at a fake Bot API (tests).
    pub fn with_base(mut self, base: &str) -> Self {
        self.base = base.trim_end_matches('/').into();
        self
    }

    /// Posts to one chat. `html` messages use Telegram's HTML markup; others
    /// are plain text.
    pub fn chat(self, chat_id: String, html: bool) -> Chat {
        Chat { bot: self, chat_id, html }
    }

    pub async fn call(&self, method: &str, body: &Value) -> Result<Value, CallError> {
        self.call_within(method, body, Duration::from_secs(15)).await
    }

    /// [`Bot::call`] with its own deadline (long polling).
    pub async fn call_within(&self, method: &str, body: &Value, timeout: Duration) -> Result<Value, CallError> {
        let url = format!("{}/bot{}/{method}", self.base, self.token);
        let resp = self.http.post(url).json(body).timeout(timeout).send().await.map_err(|e| {
            if e.is_connect() { CallError::Unsent(describe(e)) } else { CallError::Unknown(describe(e)) }
        })?;
        let status = resp.status();
        let reply: Reply = match resp.json().await {
            Ok(r) => r,
            Err(e) if status.is_server_error() => {
                return Err(CallError::Api {
                    code: status.as_u16().into(),
                    description: describe(e),
                    retry_after: None,
                });
            }
            Err(e) => return Err(CallError::Unknown(format!("decode: {}", describe(e)))),
        };
        if reply.ok {
            Ok(reply.result)
        } else {
            Err(CallError::Api {
                code: reply.error_code,
                description: reply.description,
                retry_after: reply.parameters.and_then(|p| p.retry_after),
            })
        }
    }
}

/// One chat of a bot.
pub struct Chat {
    bot: Bot,
    chat_id: String,
    html: bool,
}

impl Chat {
    fn message(&self, to: Option<&str>, text: &str) -> Value {
        let mut body = json!({
            "chat_id": to.unwrap_or(&self.chat_id),
            "text": text,
            "link_preview_options": { "is_disabled": true },
        });
        if self.html {
            body["parse_mode"] = "HTML".into();
        }
        body
    }

    pub async fn pin(&self, msg: &str) {
        let Ok(id) = msg.parse::<i64>() else { return };
        let body = json!({ "chat_id": self.chat_id, "message_id": id, "disable_notification": true });
        if let Err(err) = self.bot.call("pinChatMessage", &body).await {
            tracing::warn!(%err, "telegram pin failed");
        }
    }
}

/// Whether an API error means the request was rejected before anything was
/// posted and is worth repeating.
fn transient(code: i64) -> bool {
    code == 429 || code >= 500
}

impl Transport for Chat {
    // A duplicate alert in a public channel is better than a missing one.
    const RETRY_INTERRUPTED: bool = true;

    async fn send(&self, to: Option<&str>, text: &str, reply_to: Option<&str>) -> Sent {
        let mut body = self.message(to, text);
        if let Some(id) = reply_to.and_then(|r| r.parse::<i64>().ok()) {
            body["reply_parameters"] = json!({ "message_id": id, "allow_sending_without_reply": true });
        }
        match self.bot.call("sendMessage", &body).await {
            Ok(v) => match v.get("message_id").and_then(Value::as_i64) {
                Some(id) => Sent::Ok(id.to_string()),
                None => Sent::Failed("sendMessage: no message_id in result".into()),
            },
            Err(CallError::Api { code, description, retry_after }) if transient(code) => {
                Sent::Retry(format!("{code} {description}"), retry_after.map(Duration::from_secs))
            }
            Err(e @ CallError::Unsent(_)) => Sent::Retry(e.to_string(), None),
            Err(e) => Sent::Failed(e.to_string()),
        }
    }

    async fn edit(&self, msg: &str, text: &str) -> Edited {
        let Ok(id) = msg.parse::<i64>() else { return Edited::Gone };
        let mut body = self.message(None, text);
        body["message_id"] = id.into();
        match self.bot.call("editMessageText", &body).await {
            Ok(_) => Edited::Ok,
            Err(CallError::Api { code: 400, description, .. }) if description.contains("not modified") => Edited::Ok,
            Err(CallError::Api { code: 400, description, .. })
                if description.contains("message to edit not found") || description.contains("MESSAGE_ID_INVALID") =>
            {
                Edited::Gone
            }
            Err(CallError::Api { code, description, .. }) if transient(code) => {
                Edited::Retry(format!("{code} {description}"))
            }
            Err(e @ (CallError::Unsent(_) | CallError::Unknown(_))) => Edited::Retry(e.to_string()),
            Err(e) => Edited::Failed(e.to_string()),
        }
    }
}
