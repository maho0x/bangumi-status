//! Feeds the engine's event log through one channel's announcement state
//! machine ([`bgs_core::notify::AlertState`]).

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bgs_core::notify::{AlertState, Op, Out, Style};
use tokio::sync::broadcast::error::RecvError;

use super::Notifier;
use crate::monitor::Monitor;
use crate::now;
use crate::store::{NewMessage, Store};

/// Events read per commit.
const BATCH: i64 = 500;

pub fn state_key(channel: &str) -> String {
    format!("notify:{channel}")
}

pub async fn run(store: Store, monitor: Arc<Monitor>, channel: &'static str, style: Style, notifier: Arc<Notifier>) {
    let mut wake = monitor.subscribe();
    let key = state_key(channel);
    let mut state = loop {
        match load(&store, &monitor, &key).await {
            Ok(s) => break s,
            Err(err) => {
                tracing::warn!(channel, %err, "load notifier state");
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        }
    };
    loop {
        match step(&store, &key, channel, style, &mut state).await {
            Ok((events, msgs)) if events > 0 => {
                if msgs > 0 {
                    notifier.wake(channel);
                }
                continue; // drain a backlog before waiting
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(channel, %err, "notifier step failed");
                // The commit may or may not have landed: start over from
                // what the database says.
                match load(&store, &monitor, &key).await {
                    Ok(s) => state = s,
                    Err(err) => tracing::warn!(channel, %err, "reload notifier state"),
                }
            }
        }
        tokio::select! {
            r = wake.recv() => if let Err(RecvError::Closed) = r {
                tokio::time::sleep(Duration::from_secs(20)).await;
            },
            _ = tokio::time::sleep(Duration::from_secs(30)) => {}
        }
    }
}

/// Processes one batch of events; returns how many events it consumed and
/// how many messages it queued.
pub async fn step(
    store: &Store,
    key: &str,
    channel: &str,
    style: Style,
    state: &mut AlertState,
) -> Result<(usize, usize)> {
    let events = store.events_after(state.cursor, BATCH).await?;
    if events.is_empty() {
        return Ok((0, 0));
    }
    let mut next = state.clone();
    let outs = next.apply(style, &events, now());
    // Undecodable rows are skipped by `events_after`; never re-read them.
    next.cursor = next.cursor.max(events.last().map_or(0, |e| e.0));
    let msgs: Vec<NewMessage> = outs.into_iter().map(|o| message(channel, o)).collect();
    store.commit_notify(key, &serde_json::to_string(&next)?, &msgs, now()).await?;
    *state = next;
    Ok((events.len(), msgs.len()))
}

fn message(channel: &str, o: Out) -> NewMessage {
    NewMessage {
        channel: channel.into(),
        chat: None,
        msg: Some(o.msg),
        op: match o.op {
            Op::Send => "send",
            Op::Edit => "edit",
        },
        reply_msg: o.reply_to,
        reply_ext: None,
        text: o.text,
        dedupe_key: None,
        event_id: o.event_id,
    }
}

/// The persisted state, or — the first time a channel runs — the engine's
/// open incidents taken over silently from the current end of the log.
async fn load(store: &Store, monitor: &Monitor, key: &str) -> Result<AlertState> {
    if let Some(raw) = store.get_config(key).await? {
        match serde_json::from_str(&raw) {
            Ok(s) => return Ok(s),
            Err(err) => tracing::warn!(key, %err, "unreadable notifier state, starting over"),
        }
    }
    let cursor = store.max_event_id().await?;
    let live = monitor.live(now());
    let state = AlertState::seeded(cursor, live.iter().map(|l| (&l.key, l.open.as_slice())));
    tracing::info!(key, cursor, open = state.open_outages(), "notifier state seeded");
    store.commit_notify(key, &serde_json::to_string(&state)?, &[], now()).await?;
    Ok(state)
}
