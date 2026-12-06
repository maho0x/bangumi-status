//! Credential notices: probes whose credentials the engine stopped (or
//! resumed) trusting, for the admin chat and for each probe's operator.
//! Each reads the engine's event log from its own cursor, like the alert
//! drivers.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bgs_core::engine::{Event, EventKind};
use bgs_core::notify::format;
use bgs_core::target;
use serde::{Deserialize, Serialize};

use super::{ADMIN, DM, Notifier};
use crate::monitor::Monitor;
use crate::now;
use crate::store::{NewMessage, Store};

const KEY: &str = "notify:admin";
const DM_KEY: &str = "notify:dm";

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    cursor: i64,
}

/// Admin chat: every probe's credential notices.
pub async fn run(store: Store, monitor: Arc<Monitor>, notifier: Arc<Notifier>) {
    drive(store, monitor, notifier, ADMIN, KEY).await
}

/// Operators' own chats: notices about their probes.
pub async fn run_dm(store: Store, monitor: Arc<Monitor>, notifier: Arc<Notifier>) {
    drive(store, monitor, notifier, DM, DM_KEY).await
}

async fn drive(store: Store, monitor: Arc<Monitor>, notifier: Arc<Notifier>, channel: &'static str, key: &str) {
    let mut wake = monitor.subscribe();
    loop {
        match step(&store, channel, key).await {
            Ok(true) => {
                notifier.wake(channel);
                continue;
            }
            Ok(false) => {}
            Err(err) => tracing::warn!(%err, channel, "credential notifier step failed"),
        }
        tokio::select! {
            _ = wake.recv() => {},
            _ = tokio::time::sleep(Duration::from_secs(30)) => {}
        }
    }
}

async fn step(store: &Store, channel: &'static str, key: &str) -> Result<bool> {
    let state: State = match store.get_config(key).await? {
        Some(raw) => serde_json::from_str(&raw).unwrap_or_default(),
        None => {
            // Start from now: old credential trouble is not news.
            let s = State { cursor: store.max_event_id().await? };
            store.commit_notify(key, &serde_json::to_string(&s)?, &[], now()).await?;
            return Ok(false);
        }
    };
    let events = store.events_after(state.cursor, 500).await?;
    let Some(last) = events.last().map(|e| e.0) else { return Ok(false) };
    let mut msgs = Vec::new();
    for n in notices(&events, now()) {
        let chat = if channel == DM {
            // Only probes whose operator linked a chat and is not muted.
            let Some(chat) = store.probe_chat(&n.probe).await? else { continue };
            Some(chat)
        } else {
            None
        };
        msgs.push(
            NewMessage { chat, event_id: Some(n.event_id), ..NewMessage::text(channel, n.text) }
                .dedupe(format!("event:{}", n.event_id)),
        );
    }
    store.commit_notify(key, &serde_json::to_string(&State { cursor: last })?, &msgs, now()).await?;
    Ok(true)
}

/// A credential notice about one probe.
#[derive(Debug, PartialEq)]
pub struct Notice {
    pub event_id: i64,
    pub probe: String,
    pub text: String,
}

/// One notice per probe and direction per tick, listing the components.
/// Events older than an hour (a backlog) are dropped.
pub fn notices(events: &[(i64, Event)], now: i64) -> Vec<Notice> {
    let mut groups: BTreeMap<(i64, String, bool), (i64, Vec<String>)> = BTreeMap::new();
    for (id, e) in events {
        let (probe, invalid) = match &e.kind {
            EventKind::CredentialInvalid { probe } => (probe, true),
            EventKind::CredentialRestored { probe } => (probe, false),
            _ => continue,
        };
        if now - e.ts > 3600 {
            continue;
        }
        let g = groups.entry((e.ts, probe.clone(), invalid)).or_insert((*id, vec![]));
        g.1.push(target::label(&e.key.domain, e.key.kind));
    }
    groups
        .into_iter()
        .map(|((_, probe, invalid), (event_id, labels))| Notice {
            event_id,
            text: if invalid {
                format::credential_invalid(&probe, &labels)
            } else {
                format::credential_restored(&probe, &labels)
            },
            probe,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use bgs_core::target::ComponentKey;
    use bgs_proto::Kind;

    #[test]
    fn credential_notices_group_by_probe() {
        let ev = |id: i64, ts: i64, domain: &str, kind: EventKind| {
            (id, Event { ts, key: ComponentKey::new(domain, Kind::Auth), kind, incident: None })
        };
        let bad = |p: &str| EventKind::CredentialInvalid { probe: p.into() };
        let events = vec![
            ev(1, 100, "bgm.tv", bad("osaka-2")),
            ev(2, 100, "bangumi.tv", bad("osaka-2")),
            ev(3, 100, "api.bgm.tv", bad("hk-1")),
            ev(4, 100, "bgm.tv", EventKind::Opened),
            ev(5, 120, "bgm.tv", EventKind::CredentialRestored { probe: "osaka-2".into() }),
        ];
        let got = notices(&events, 200);
        assert_eq!(got.len(), 3);
        assert_eq!((got[0].event_id, got[0].probe.as_str()), (3, "hk-1"));
        assert!(got[0].text.starts_with("探针凭证失效：hk-1"));
        assert!(got[1].text.contains("bgm.tv · Authenticated、bangumi.tv · Authenticated"), "{}", got[1].text);
        assert!(got[2].text.starts_with("探针凭证恢复：osaka-2"));
        assert!(notices(&events, 120 + 3601).is_empty());
    }
}
