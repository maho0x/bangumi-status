//! Chat notifications, through one outbox.
//!
//! ```text
//! incident_events ──► alerts driver (per channel, bgs_core::notify) ──┐
//!                └──► admin driver (credential notices) ─────────────┤
//! daily report, pinned summary, OneBot health / mentions, wiki ──────┼─► notify_outbox ─► sender (per channel)
//! ```
//!
//! Drivers read the engine's event log from their own persisted cursor and
//! commit the messages they derive together with their state, so a restart
//! neither loses nor repeats an announcement. One sender per channel delivers
//! in order. A message that may have reached the chat is never retried;
//! one that certainly did not (connection refused, rate limited, 5xx) is
//! retried with backoff. Nothing here debounces: the engine already did.
//!
//! `NOTIFY_DRY_RUN` records every message as `dry_run` without sending.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bgs_core::notify::Style;
use tokio::sync::Notify;

use crate::config::Config;
use crate::monitor::Monitor;
use crate::status::StatusService;
use crate::store::{NewMessage, Store};

pub mod admin;
pub mod alerts;
pub mod onebot;
pub mod outbox;
pub mod qq;
mod summary;
pub mod telegram;

pub const TELEGRAM: &str = "telegram";
pub const QQ: &str = "qq";
pub const ONEBOT: &str = "onebot";
pub const ADMIN: &str = "admin";
/// Direct messages to operators; each row names its chat.
pub const DM: &str = "dm";

/// The outcome of posting a message.
#[derive(Debug)]
pub enum Sent {
    /// Delivered; the chat's id for it, to quote or edit later.
    Ok(String),
    /// Certainly not delivered; try again (after the given delay, if any).
    Retry(String, Option<Duration>),
    /// Not delivered, or not known to be: never repeated.
    Failed(String),
}

/// The outcome of rewriting a message.
#[derive(Debug)]
pub enum Edited {
    Ok,
    /// The message no longer exists: post the text anew.
    Gone,
    Retry(String),
    Failed(String),
}

/// A chat a channel posts to.
pub trait Transport: Send + Sync + 'static {
    /// Whether a delivery cut short by a crash may be repeated. Channels
    /// where a duplicate is worse than a gap say no.
    const RETRY_INTERRUPTED: bool;

    /// Posts `text`, to chat `to` on channels that serve many chats.
    fn send(&self, to: Option<&str>, text: &str, reply_to: Option<&str>) -> impl Future<Output = Sent> + Send;

    fn edit(&self, _msg: &str, _text: &str) -> impl Future<Output = Edited> + Send {
        async { Edited::Failed("this chat cannot edit messages".into()) }
    }
}

/// Queues messages and wakes channel senders.
pub struct Notifier {
    store: Store,
    wakes: BTreeMap<&'static str, Arc<Notify>>,
}

impl Notifier {
    /// Whether `channel` is configured.
    pub fn has(&self, channel: &str) -> bool {
        self.wakes.contains_key(channel)
    }

    /// Queues `m` unless its channel is off or its dedupe key was used.
    pub async fn enqueue(&self, m: NewMessage) -> Result<Option<i64>> {
        let Some(wake) = self.wakes.get(m.channel.as_str()) else { return Ok(None) };
        let id = self.store.enqueue(&m, crate::now()).await?;
        if id.is_some() {
            wake.notify_one();
        }
        Ok(id)
    }

    pub fn wake(&self, channel: &str) {
        if let Some(w) = self.wakes.get(channel) {
            w.notify_one();
        }
    }
}

/// Starts every configured channel and its jobs.
pub fn start(cfg: &Config, store: Store, monitor: Arc<Monitor>, status: Arc<StatusService>) -> Result<Arc<Notifier>> {
    let http = crate::net::http_client(&cfg.bangumi_user_agent, false)?;
    let dry = cfg.notify_dry_run;
    let bot = cfg.telegram_token.as_ref().map(|t| telegram::Bot::new(http.clone(), t));
    let channel_chat = bot.clone().zip(cfg.telegram_chat_id.clone()).map(|(b, c)| Arc::new(b.chat(c, true)));
    let admin_chat = bot.clone().zip(cfg.admin_chat_id.clone()).map(|(b, c)| Arc::new(b.chat(c, false)));
    let dm_chat = bot.clone().filter(|_| cfg.console_enabled()).map(|b| Arc::new(b.chat(String::new(), false)));
    let (official_alerts, onebot_alerts) = cfg.qq_alert_paths();
    let official = official_alerts.then(|| {
        Arc::new(qq::Official::new(
            http.clone(),
            cfg.qq_app_id.clone().unwrap_or_default(),
            cfg.qq_app_secret.clone().unwrap_or_default(),
            cfg.qq_group_openid.clone().unwrap_or_default(),
        ))
    });
    let onebot = cfg.onebot_url.as_ref().map(|url| {
        Arc::new(onebot::OneBot::new(
            http.clone(),
            url,
            cfg.onebot_token.clone().unwrap_or_default(),
            cfg.onebot_group_id,
        ))
    });

    let mut wakes = BTreeMap::new();
    for (name, on) in [
        (TELEGRAM, channel_chat.is_some()),
        (QQ, official.is_some()),
        (ONEBOT, cfg.onebot_ready()),
        (ADMIN, admin_chat.is_some()),
        (DM, dm_chat.is_some()),
    ] {
        if on {
            wakes.insert(name, Arc::new(Notify::new()));
        }
    }
    let notifier = Arc::new(Notifier { store: store.clone(), wakes });
    let wake = |c: &str| notifier.wakes[c].clone();
    let mode = if dry { "dry run" } else { "live" };

    if let Some(chat) = channel_chat {
        tokio::spawn(outbox::run(store.clone(), TELEGRAM, chat.clone(), wake(TELEGRAM), dry));
        tokio::spawn(alerts::run(store.clone(), monitor.clone(), TELEGRAM, Style::Telegram, notifier.clone()));
        tokio::spawn(summary::pinned(store.clone(), status.clone(), chat, dry));
        tokio::spawn(summary::daily(notifier.clone(), status.clone()));
        tracing::info!(mode, "telegram channel notifications enabled");
    }
    if let Some(qq) = official {
        tokio::spawn(outbox::run(store.clone(), QQ, qq, wake(QQ), dry));
        tokio::spawn(alerts::run(store.clone(), monitor.clone(), QQ, Style::Qq, notifier.clone()));
        tracing::info!(mode, "qq official bot alerts enabled");
    } else if cfg.qq_app_secret.is_some() {
        tracing::info!("qq official bot alerts off; /api/qqbot/callback logs group_openid values");
    }
    if let Some(ob) = &onebot {
        if cfg.onebot_ready() {
            tokio::spawn(outbox::run(store.clone(), ONEBOT, ob.clone(), wake(ONEBOT), dry));
            if onebot_alerts {
                tokio::spawn(alerts::run(store.clone(), monitor.clone(), ONEBOT, Style::Qq, notifier.clone()));
            }
            if let Some(ws) = cfg.onebot_ws_url.clone() {
                tokio::spawn(onebot::mentions(
                    ws,
                    cfg.onebot_token.clone().unwrap_or_default(),
                    cfg.onebot_group_id.unwrap_or_default(),
                    notifier.clone(),
                    status.clone(),
                    cfg.public_url.clone(),
                ));
            }
            tracing::info!(mode, alerts = onebot_alerts, mentions = cfg.onebot_ws_url.is_some(), "onebot enabled");
        } else {
            tracing::info!("onebot alerts off until ONEBOT_GROUP_ID is configured");
        }
        if notifier.has(ADMIN) {
            tokio::spawn(onebot::watch_health(ob.clone(), store.clone(), notifier.clone()));
        }
    }
    if let Some(chat) = admin_chat {
        tokio::spawn(outbox::run(store.clone(), ADMIN, chat, wake(ADMIN), dry));
        tokio::spawn(admin::run(store.clone(), monitor.clone(), notifier.clone()));
        tracing::info!(mode, "admin notices enabled");
    }
    if let Some(chat) = dm_chat {
        tokio::spawn(outbox::run(store.clone(), DM, chat, wake(DM), dry));
        tokio::spawn(admin::run_dm(store.clone(), monitor.clone(), notifier.clone()));
        tracing::info!(mode, "operator direct messages enabled");
    }
    Ok(notifier)
}
