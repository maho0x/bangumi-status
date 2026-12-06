//! The Telegram channel's pinned status summary and its daily report.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bgs_core::cst;
use bgs_core::notify::format::{self, DailyItem};
use bgs_proto::Kind;
use bgs_proto::api::Overall;

use super::telegram::Chat;
use super::{Edited, Notifier, Sent, TELEGRAM, Transport};
use crate::now;
use crate::status::StatusService;
use crate::store::{NewMessage, Store};

/// Same key as the Go notifier, so the cutover keeps editing the same message.
const PINNED_KEY: &str = "telegram_pinned_msg_id";
/// Edits are at least this far apart (Telegram rate-limits edits per chat).
const MIN_GAP: Duration = Duration::from_secs(15);

/// Keeps the pinned summary in step with the snapshot, sending and pinning a
/// new one the first time or after the old one disappears.
pub async fn pinned(store: Store, status: Arc<StatusService>, chat: Arc<Chat>, dry_run: bool) {
    let mut rx = status.watch();
    let mut pinned = store.get_config(PINNED_KEY).await.ok().flatten();
    let mut last_text = String::new();
    let mut last_edit: Option<Instant> = None;
    loop {
        tokio::select! {
            r = rx.changed() => if r.is_err() { return },
            _ = tokio::time::sleep(Duration::from_secs(60)) => {}
        }
        if let Some(gap) = last_edit.map(|t| t.elapsed()).filter(|e| *e < MIN_GAP) {
            tokio::time::sleep(MIN_GAP - gap).await;
        }
        let Some(o) = status.get() else { continue };
        let text = format::summary(&o, now());
        if text == last_text {
            continue;
        }
        if dry_run {
            tracing::debug!(text, "dry run: pinned summary not edited");
            last_text = text;
            continue;
        }
        last_edit = Some(Instant::now());
        if let Some(id) = &pinned {
            match chat.edit(id, &text).await {
                Edited::Ok => {
                    last_text = text;
                    continue;
                }
                Edited::Gone => tracing::info!(msg = id, "pinned summary gone, sending a new one"),
                Edited::Retry(err) | Edited::Failed(err) => {
                    tracing::warn!(err, "pinned summary edit failed");
                    continue;
                }
            }
        }
        match chat.send(None, &text, None).await {
            Sent::Ok(id) => {
                chat.pin(&id).await;
                if let Err(err) = store.set_config(PINNED_KEY, &id).await {
                    tracing::warn!(%err, "save pinned summary id");
                }
                tracing::info!(msg = id, "pinned summary sent");
                pinned = Some(id);
                last_text = text;
            }
            Sent::Retry(err, _) | Sent::Failed(err) => tracing::warn!(err, "pinned summary send failed"),
        }
    }
}

/// Posts yesterday's authenticated uptime for the main sites just after CST
/// midnight. A restart within the first hour of the day catches up; the
/// dedupe key keeps it to one report per day.
pub async fn daily(notifier: Arc<Notifier>, status: Arc<StatusService>) {
    let mut catch_up = now() - cst::day_start(now()) < 3600;
    loop {
        if !catch_up {
            let now = now();
            let next = cst::day_start(now) + cst::DAY_S + 10;
            tokio::time::sleep(Duration::from_secs((next - now) as u64)).await;
        }
        catch_up = false;
        let yesterday = cst::day_label(cst::day_start(now()) - 1);
        // Yesterday's uptime ends at midnight: recompute the strip now rather
        // than read one cached from before it.
        status.invalidate_history().await;
        let overall = match status.refresh(now()).await {
            Ok(o) => o,
            Err(err) => {
                tracing::error!(%err, "daily report: refresh failed");
                tokio::time::sleep(Duration::from_secs(60)).await;
                continue;
            }
        };
        let items = daily_items(&overall, &yesterday);
        if items.is_empty() {
            continue;
        }
        let m =
            NewMessage::text(TELEGRAM, format::daily_report(&yesterday, &items)).dedupe(format!("daily:{yesterday}"));
        match notifier.enqueue(m).await {
            Ok(Some(_)) => tracing::info!(date = yesterday, "daily report queued"),
            Ok(None) => {}
            Err(err) => tracing::error!(%err, "daily report"),
        }
    }
}

/// The main sites' authenticated buckets for `day`, where data exists.
pub fn daily_items(o: &Overall, day: &str) -> Vec<DailyItem> {
    ["bgm.tv", "bangumi.tv"]
        .into_iter()
        .filter_map(|domain| {
            let c = o.components.iter().find(|c| c.domain == domain && c.kind == Kind::Auth)?;
            let b = c.days.iter().find(|b| b.day == day && b.total > 0)?;
            Some(DailyItem { domain: domain.into(), status: b.status, uptime: b.uptime })
        })
        .collect()
}
