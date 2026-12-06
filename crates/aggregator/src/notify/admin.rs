//! Operational notices for the admin chat: probe credentials the engine
//! stopped (or resumed) trusting. Reads the engine's event log from its own
//! cursor, like the alert drivers.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bgs_core::engine::{Event, EventKind};
use bgs_core::notify::format;
use bgs_core::target;
use serde::{Deserialize, Serialize};

use super::{ADMIN, Notifier};
use crate::monitor::Monitor;
use crate::now;
use crate::store::{NewMessage, Store};

const KEY: &str = "notify:admin";

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    cursor: i64,
}

pub async fn run(store: Store, monitor: Arc<Monitor>, notifier: Arc<Notifier>) {
    let mut wake = monitor.subscribe();
    loop {
        match step(&store).await {
            Ok(true) => {
                notifier.wake(ADMIN);
                continue;
            }
            Ok(false) => {}
            Err(err) => tracing::warn!(%err, "admin notifier step failed"),
        }
        tokio::select! {
            _ = wake.recv() => {},
            _ = tokio::time::sleep(Duration::from_secs(30)) => {}
        }
    }
}

async fn step(store: &Store) -> Result<bool> {
    let state: State = match store.get_config(KEY).await? {
        Some(raw) => serde_json::from_str(&raw).unwrap_or_default(),
        None => {
            // Start from now: old credential trouble is not news.
            let s = State { cursor: store.max_event_id().await? };
            store.commit_notify(KEY, &serde_json::to_string(&s)?, &[], now()).await?;
            return Ok(false);
        }
    };
    let events = store.events_after(state.cursor, 500).await?;
    let Some(last) = events.last().map(|e| e.0) else { return Ok(false) };
    let msgs = notices(&events, now());
    store.commit_notify(KEY, &serde_json::to_string(&State { cursor: last })?, &msgs, now()).await?;
    Ok(true)
}

/// One message per probe and direction per tick, listing the components.
/// Notices about events older than an hour (a backlog) are dropped.
pub fn notices(events: &[(i64, Event)], now: i64) -> Vec<NewMessage> {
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
        .map(|((_, probe, invalid), (id, labels))| {
            let text = if invalid {
                format::credential_invalid(&probe, &labels)
            } else {
                format::credential_restored(&probe, &labels)
            };
            NewMessage { event_id: Some(id), ..NewMessage::text(ADMIN, text) }.dedupe(format!("event:{id}"))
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
        assert_eq!(got[0].dedupe_key.as_deref(), Some("event:3"));
        assert!(got[0].text.starts_with("探针凭证失效：hk-1"));
        assert!(got[1].text.contains("bgm.tv · Authenticated、bangumi.tv · Authenticated"), "{}", got[1].text);
        assert!(got[2].text.starts_with("探针凭证恢复：osaka-2"));
        assert!(notices(&events, 120 + 3601).is_empty());
    }
}
