//! The notification outbox (`notify_outbox`) and the engine event log the
//! notifiers consume.

use anyhow::Result;
use bgs_core::engine::Event;

use super::Store;

/// A message to queue.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewMessage {
    pub channel: String,
    /// The chat, for channels that post to many (direct messages).
    pub chat: Option<String>,
    pub msg: Option<i64>,
    /// `send` or `edit`.
    pub op: &'static str,
    pub reply_msg: Option<i64>,
    pub reply_ext: Option<String>,
    pub text: String,
    /// Queued at most once per channel.
    pub dedupe_key: Option<String>,
    pub event_id: Option<i64>,
}

impl NewMessage {
    /// A standalone message.
    pub fn text(channel: &str, text: impl Into<String>) -> Self {
        Self { channel: channel.into(), op: "send", text: text.into(), ..Default::default() }
    }

    pub fn dedupe(mut self, key: impl Into<String>) -> Self {
        self.dedupe_key = Some(key.into());
        self
    }
}

#[derive(Clone, Debug)]
pub struct OutboxRow {
    pub id: i64,
    pub channel: String,
    pub chat: Option<String>,
    pub msg: Option<i64>,
    pub op: String,
    pub reply_msg: Option<i64>,
    pub reply_ext: Option<String>,
    pub text: String,
    pub created_at: i64,
    pub state: String,
    pub attempts: i32,
    pub next_try: i64,
    pub r#ref: Option<String>,
    pub error: Option<String>,
    pub sent_at: Option<i64>,
}

impl Store {
    /// Engine events after `after`, oldest first.
    pub async fn events_after(&self, after: i64, limit: i64) -> Result<Vec<(i64, Event)>> {
        let rows =
            sqlx::query!("SELECT id, detail FROM incident_events WHERE id > $1 ORDER BY id LIMIT $2", after, limit)
                .fetch_all(&self.pool)
                .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            match serde_json::from_value::<Event>(r.detail) {
                Ok(e) => out.push((r.id, e)),
                // Unreadable rows still advance the cursor: skipping one beats
                // stalling every later notification behind it.
                Err(err) => tracing::warn!(id = r.id, %err, "skipping undecodable engine event"),
            }
        }
        Ok(out)
    }

    pub async fn max_event_id(&self) -> Result<i64> {
        Ok(sqlx::query_scalar!(r#"SELECT COALESCE(MAX(id), 0) AS "id!" FROM incident_events"#)
            .fetch_one(&self.pool)
            .await?)
    }

    /// Saves a notifier's state together with the messages it produced, so a
    /// crash can neither lose them nor queue them twice.
    pub async fn commit_notify(&self, state_key: &str, state: &str, msgs: &[NewMessage], now: i64) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query!(
            "INSERT INTO config (key, value) VALUES ($1, $2) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
            state_key,
            state
        )
        .execute(&mut *tx)
        .await?;
        for m in msgs {
            insert(&mut *tx, m, now).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Queues a message; `None` when its dedupe key was queued before.
    pub async fn enqueue(&self, m: &NewMessage, now: i64) -> Result<Option<i64>> {
        insert(&self.pool, m, now).await
    }

    /// The oldest undelivered message of a channel.
    pub async fn next_outbox(&self, channel: &str) -> Result<Option<OutboxRow>> {
        Ok(sqlx::query_as!(
            OutboxRow,
            r#"SELECT id, channel, chat, msg, op, reply_msg, reply_ext, text, created_at, state, attempts, next_try,
                      ref AS "ref", error, sent_at
               FROM notify_outbox WHERE channel = $1 AND state = 'pending' ORDER BY id LIMIT 1"#,
            channel
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn recent_outbox(&self, limit: i64) -> Result<Vec<OutboxRow>> {
        Ok(sqlx::query_as!(
            OutboxRow,
            r#"SELECT id, channel, chat, msg, op, reply_msg, reply_ext, text, created_at, state, attempts, next_try,
                      ref AS "ref", error, sent_at
               FROM notify_outbox ORDER BY id DESC LIMIT $1"#,
            limit
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// Settles messages a crash left mid-delivery: retried where a duplicate
    /// is acceptable, abandoned where it is not.
    pub async fn recover_inflight(&self, channel: &str, retry: bool) -> Result<u64> {
        let state = if retry { "pending" } else { "abandoned" };
        Ok(sqlx::query!(
            "UPDATE notify_outbox SET state = $2, error = 'interrupted by a restart' WHERE channel = $1 AND state = 'sending'",
            channel,
            state
        )
        .execute(&self.pool)
        .await?
        .rows_affected())
    }

    /// The chat id a message number was last delivered as.
    pub async fn msg_ref(&self, channel: &str, msg: i64) -> Result<Option<String>> {
        Ok(sqlx::query_scalar!(
            r#"SELECT ref AS "ref!" FROM notify_outbox WHERE channel = $1 AND msg = $2 AND ref IS NOT NULL
               ORDER BY id DESC LIMIT 1"#,
            channel,
            msg
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Whether a later edit of the same message is queued (this one is moot).
    pub async fn superseded(&self, row: &OutboxRow) -> Result<bool> {
        let Some(msg) = row.msg else { return Ok(false) };
        Ok(sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM notify_outbox WHERE channel = $1 AND msg = $2 AND op = 'edit'
                              AND id > $3 AND state = 'pending') AS "x!""#,
            row.channel,
            msg,
            row.id
        )
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn mark_sending(&self, id: i64) -> Result<()> {
        sqlx::query!("UPDATE notify_outbox SET state = 'sending' WHERE id = $1", id).execute(&self.pool).await?;
        Ok(())
    }

    /// Records a final outcome.
    pub async fn settle(&self, id: i64, state: &str, r#ref: Option<&str>, error: Option<&str>, now: i64) -> Result<()> {
        sqlx::query!(
            r#"UPDATE notify_outbox SET state = $2, ref = COALESCE($3, ref), error = $4, sent_at = $5 WHERE id = $1"#,
            id,
            state,
            r#ref,
            error,
            now
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn retry_later(&self, id: i64, next_try: i64, error: &str) -> Result<()> {
        sqlx::query!(
            "UPDATE notify_outbox SET state = 'pending', next_try = $2, error = $3, attempts = attempts + 1 WHERE id = $1",
            id,
            next_try,
            error
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Drops delivery history older than `before`.
    pub async fn purge_outbox(&self, before: i64) -> Result<u64> {
        Ok(sqlx::query!(
            "DELETE FROM notify_outbox WHERE created_at < $1 AND state NOT IN ('pending', 'sending')",
            before
        )
        .execute(&self.pool)
        .await?
        .rows_affected())
    }
}

async fn insert<'e>(ex: impl sqlx::PgExecutor<'e>, m: &NewMessage, now: i64) -> Result<Option<i64>> {
    Ok(sqlx::query_scalar!(
        r#"INSERT INTO notify_outbox (channel, msg, op, reply_msg, reply_ext, text, dedupe_key, event_id, created_at, chat)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
           ON CONFLICT (channel, dedupe_key) WHERE dedupe_key IS NOT NULL DO NOTHING
           RETURNING id"#,
        m.channel,
        m.msg,
        m.op,
        m.reply_msg,
        m.reply_ext,
        m.text,
        m.dedupe_key,
        m.event_id,
        now,
        m.chat
    )
    .fetch_optional(ex)
    .await?)
}
