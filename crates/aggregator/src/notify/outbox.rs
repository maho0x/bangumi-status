//! Delivers one channel's outbox, strictly in order.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::Notify;

use super::{Edited, Sent, Transport};
use crate::now;
use crate::store::{OutboxRow, Store};

/// Seconds to wait after the n-th retryable failure.
const BACKOFF: [i64; 5] = [10, 30, 60, 120, 300];
const MAX_ATTEMPTS: i32 = 8;
/// A message stuck this long (the chat API was down) is no longer news.
const EXPIRE_AFTER: i64 = 1800;

pub async fn run<T: Transport>(store: Store, channel: &'static str, t: Arc<T>, wake: Arc<Notify>, dry_run: bool) {
    match store.recover_inflight(channel, T::RETRY_INTERRUPTED).await {
        Ok(0) => {}
        Ok(n) => tracing::warn!(
            channel,
            count = n,
            retry = T::RETRY_INTERRUPTED,
            "settled deliveries cut short by a restart"
        ),
        Err(err) => tracing::warn!(channel, %err, "settle interrupted deliveries"),
    }
    loop {
        let row = match store.next_outbox(channel).await {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(channel, %err, "read outbox");
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            }
        };
        let Some(row) = row else {
            let _ = tokio::time::timeout(Duration::from_secs(60), wake.notified()).await;
            continue;
        };
        let wait = row.next_try - now();
        if wait > 0 {
            let _ = tokio::time::timeout(Duration::from_secs(wait as u64), wake.notified()).await;
            continue;
        }
        if let Err(err) = deliver(&store, &*t, &row, dry_run).await {
            tracing::warn!(channel, id = row.id, %err, "outbox bookkeeping failed");
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }
}

/// Delivers one message and records the outcome.
pub async fn deliver<T: Transport>(store: &Store, t: &T, row: &OutboxRow, dry_run: bool) -> Result<()> {
    let now = now();
    let channel = row.channel.as_str();
    if row.op == "edit" && store.superseded(row).await? {
        return store.settle(row.id, "superseded", None, None, now).await;
    }
    if dry_run {
        tracing::info!(channel, id = row.id, op = row.op, reply = ?row.reply_msg, text = row.text, "dry run: not sent");
        return store.settle(row.id, "dry_run", Some(&format!("dry-{}", row.id)), None, now).await;
    }
    if now - row.created_at > EXPIRE_AFTER {
        tracing::warn!(channel, id = row.id, "dropping a message queued too long ago");
        return store.settle(row.id, "failed", None, Some("expired before it could be delivered"), now).await;
    }
    let reply = match (&row.reply_ext, row.reply_msg) {
        (Some(ext), _) => Some(ext.clone()),
        (None, Some(m)) => store.msg_ref(channel, m).await?,
        _ => None,
    }
    .filter(|r| !r.is_empty());

    if row.op == "edit"
        && let Some(target) = match row.msg {
            Some(m) => store.msg_ref(channel, m).await?.filter(|r| !r.is_empty()),
            None => None,
        }
    {
        match t.edit(&target, &row.text).await {
            Edited::Ok => {
                tracing::info!(channel, id = row.id, msg = target, "message edited");
                return store.settle(row.id, "sent", Some(&target), None, now).await;
            }
            Edited::Gone => tracing::info!(channel, id = row.id, msg = target, "message to edit is gone, posting anew"),
            Edited::Retry(err) => return retry(store, row, &err, None, now).await,
            Edited::Failed(err) => {
                tracing::warn!(channel, id = row.id, err, "edit failed");
                return store.settle(row.id, "failed", None, Some(&err), now).await;
            }
        }
    }
    // A send, or an edit whose original never arrived or is gone: the edit
    // carries the full text, so it is posted as a message of its own.
    if !T::RETRY_INTERRUPTED {
        store.mark_sending(row.id).await?;
    }
    match t.send(row.chat.as_deref(), &row.text, reply.as_deref()).await {
        Sent::Ok(r) => {
            tracing::info!(channel, id = row.id, msg = r, "message sent");
            store.settle(row.id, "sent", Some(&r), None, now).await
        }
        Sent::Retry(err, after) => retry(store, row, &err, after, now).await,
        Sent::Failed(err) => {
            tracing::warn!(channel, id = row.id, err, "send failed");
            store.settle(row.id, "failed", None, Some(&err), now).await
        }
    }
}

async fn retry(store: &Store, row: &OutboxRow, err: &str, after: Option<Duration>, now: i64) -> Result<()> {
    if row.attempts + 1 >= MAX_ATTEMPTS {
        tracing::warn!(channel = row.channel, id = row.id, err, "giving up after repeated failures");
        return store.settle(row.id, "failed", None, Some(err), now).await;
    }
    let delay = after.map_or(BACKOFF[(row.attempts as usize).min(BACKOFF.len() - 1)], |d| d.as_secs() as i64);
    tracing::warn!(channel = row.channel, id = row.id, err, delay, "delivery failed, will retry");
    store.retry_later(row.id, now + delay.max(1), err).await
}
