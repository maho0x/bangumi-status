//! Notifications end to end against a fake Telegram Bot API: engine events
//! in the database → alert state machine → outbox → delivery.

mod common;

use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{Path, State};
use bgs_aggregator::notify::telegram::{Bot, Chat};
use bgs_aggregator::notify::{Sent, TELEGRAM, Transport, alerts, outbox};
use bgs_aggregator::store::{NewMessage, Store};
use bgs_core::engine::{Event, EventKind, Incident};
use bgs_core::notify::{AlertState, Style};
use bgs_core::target::ComponentKey;
use bgs_proto::{Kind, Status};
use serde_json::{Value, json};

#[derive(Default)]
struct Fake {
    calls: Vec<(String, Value)>,
    next_id: i64,
    edit_gone: bool,
    rate_limited: u32,
}

/// A Bot API stand-in on a random local port.
async fn fake_telegram() -> (String, Arc<Mutex<Fake>>) {
    let state = Arc::new(Mutex::new(Fake { next_id: 100, ..Default::default() }));
    async fn handle(
        State(s): State<Arc<Mutex<Fake>>>,
        Path((_, method)): Path<(String, String)>,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        let mut s = s.lock().unwrap();
        if s.rate_limited > 0 {
            s.rate_limited -= 1;
            return Json(
                json!({"ok": false, "error_code": 429, "description": "Too Many Requests", "parameters": {"retry_after": 1}}),
            );
        }
        s.calls.push((method.clone(), body));
        Json(match method.as_str() {
            "sendMessage" => {
                s.next_id += 1;
                json!({"ok": true, "result": {"message_id": s.next_id}})
            }
            "editMessageText" if s.edit_gone => {
                json!({"ok": false, "error_code": 400, "description": "Bad Request: message to edit not found"})
            }
            _ => json!({"ok": true, "result": true}),
        })
    }
    let app = axum::Router::new().route("/{bot}/{method}", axum::routing::post(handle)).with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), state)
}

fn client() -> reqwest::Client {
    bgs_aggregator::net::http_client("test", false).unwrap()
}

fn event(ts: i64, domain: &str, kind: EventKind, current: Status, start: i64) -> Event {
    let resolved = kind == EventKind::Resolved;
    Event {
        ts,
        key: ComponentKey::new(domain, Kind::Auth),
        kind,
        incident: Some(Incident {
            start_ts: start,
            end_ts: resolved.then_some(ts - 180),
            last_bad_ts: ts,
            status: current,
            current,
            ..Default::default()
        }),
    }
}

/// Delivers everything queued for the channel.
async fn drain(store: &Store, chat: &Chat, dry_run: bool) {
    while let Some(row) = store.next_outbox(TELEGRAM).await.unwrap() {
        if row.next_try > bgs_aggregator::now() {
            break;
        }
        outbox::deliver(store, chat, &row, dry_run).await.unwrap();
    }
}

async fn step(store: &Store, state: &mut AlertState) -> usize {
    alerts::step(store, &alerts::state_key(TELEGRAM), TELEGRAM, Style::Telegram, state).await.unwrap().1
}

#[tokio::test]
async fn telegram_alerts_merge_quote_and_survive_deleted_messages() {
    let db = scratch_db!();
    let store = db.store.clone();
    let (base, fake) = fake_telegram().await;
    let chat = Bot::new(client(), "TOKEN").with_base(&base).chat("CHAT".into(), true);
    let mut state = AlertState::seeded(0, []);
    let t = bgs_aggregator::now() - 300;

    store.insert_events(&[event(t, "bgm.tv", EventKind::Opened, Status::Down, t - 40)]).await.unwrap();
    assert_eq!(step(&store, &mut state).await, 1);
    drain(&store, &chat, false).await;
    // Within the merge window: rewritten into the first message, which by
    // now has been deleted, so the merged text is posted anew.
    fake.lock().unwrap().edit_gone = true;
    store.insert_events(&[event(t + 40, "bangumi.tv", EventKind::Opened, Status::Down, t)]).await.unwrap();
    assert_eq!(step(&store, &mut state).await, 1);
    drain(&store, &chat, false).await;
    fake.lock().unwrap().edit_gone = false;
    // Both recover in one tick: one message quoting the surviving outage post.
    store
        .insert_events(&[
            event(t + 240, "bangumi.tv", EventKind::Resolved, Status::Ok, t),
            event(t + 240, "bgm.tv", EventKind::Resolved, Status::Ok, t - 40),
        ])
        .await
        .unwrap();
    assert_eq!(step(&store, &mut state).await, 1);
    drain(&store, &chat, false).await;

    let calls = fake.lock().unwrap().calls.clone();
    let summary: Vec<String> =
        calls.iter().map(|(m, b)| format!("{m} {} {}", b["message_id"], b["reply_parameters"]["message_id"])).collect();
    assert_eq!(
        summary,
        ["sendMessage null null", "editMessageText 101 null", "sendMessage null null", "sendMessage null 102"],
    );
    assert_eq!(calls[0].1["parse_mode"], "HTML");
    assert!(calls[2].1["text"].as_str().unwrap().contains("<b>bgm.tv</b> 中断\n🔴 <b>bangumi.tv</b> 中断"));
    assert!(calls[3].1["text"].as_str().unwrap().contains("<b>bgm.tv、bangumi.tv</b> 恢复正常"));

    // Everything settled; the replacement is what message 1 now resolves to.
    assert!(store.next_outbox(TELEGRAM).await.unwrap().is_none());
    assert_eq!(store.msg_ref(TELEGRAM, 1).await.unwrap().as_deref(), Some("102"));
    let rows = store.recent_outbox(10).await.unwrap();
    assert!(rows.iter().all(|r| r.state == "sent"), "{rows:#?}");

    // The state survives a restart: the persisted copy equals the live one.
    let saved: AlertState =
        serde_json::from_str(&store.get_config(&alerts::state_key(TELEGRAM)).await.unwrap().unwrap()).unwrap();
    assert_eq!(saved, state);
    db.drop().await;
}

#[tokio::test]
async fn outbox_retries_dedupes_and_dry_runs() {
    let db = scratch_db!();
    let store = db.store.clone();
    let (base, fake) = fake_telegram().await;
    let chat = Bot::new(client(), "TOKEN").with_base(&base).chat("CHAT".into(), false);
    let now = bgs_aggregator::now();

    // Rate limited: kept for later, with the API's delay.
    fake.lock().unwrap().rate_limited = 1;
    let id = store.enqueue(&NewMessage::text(TELEGRAM, "hello").dedupe("k1"), now).await.unwrap().unwrap();
    assert_eq!(store.enqueue(&NewMessage::text(TELEGRAM, "hello").dedupe("k1"), now).await.unwrap(), None);
    let row = store.next_outbox(TELEGRAM).await.unwrap().unwrap();
    outbox::deliver(&store, &chat, &row, false).await.unwrap();
    let row = store.next_outbox(TELEGRAM).await.unwrap().unwrap();
    assert_eq!((row.id, row.attempts, row.state.as_str()), (id, 1, "pending"));
    assert!(row.next_try > now && row.error.as_deref().unwrap().contains("429"));
    outbox::deliver(&store, &chat, &row, false).await.unwrap();
    let calls = fake.lock().unwrap().calls.clone();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].1.get("parse_mode").is_none(), "plain-text chat");

    // Dry run: recorded, never sent, and still quotable.
    store.enqueue(&NewMessage { msg: Some(7), ..NewMessage::text(TELEGRAM, "dry") }, now).await.unwrap();
    drain(&store, &chat, true).await;
    assert_eq!(fake.lock().unwrap().calls.len(), 1);
    let ref7 = store.msg_ref(TELEGRAM, 7).await.unwrap().unwrap();
    assert!(ref7.starts_with("dry-"));

    // A crash mid-delivery: abandoned where duplicates are unacceptable.
    store.enqueue(&NewMessage::text("onebot", "x"), now).await.unwrap();
    let row = store.next_outbox("onebot").await.unwrap().unwrap();
    store.mark_sending(row.id).await.unwrap();
    assert_eq!(store.recover_inflight("onebot", false).await.unwrap(), 1);
    assert!(store.next_outbox("onebot").await.unwrap().is_none());

    // A message the chat API could not take for half an hour is dropped.
    store.enqueue(&NewMessage::text(TELEGRAM, "old"), now - 3600).await.unwrap();
    drain(&store, &chat, false).await;
    assert_eq!(fake.lock().unwrap().calls.len(), 1);
    assert_eq!(store.recent_outbox(1).await.unwrap()[0].error.as_deref(), Some("expired before it could be delivered"));
    db.drop().await;
}

#[tokio::test]
async fn transport_errors_are_classified() {
    // Nothing listens here: the request never leaves, so it is retryable.
    let chat = Bot::new(client(), "TOKEN").with_base("http://127.0.0.1:9").chat("C".into(), true);
    match chat.send(None, "x", None).await {
        Sent::Retry(err, None) => assert!(!err.contains("TOKEN"), "bot token leaked into {err:?}"),
        other => panic!("{other:?}"),
    }
}
