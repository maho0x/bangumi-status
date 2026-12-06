-- Every chat message the aggregator posts or edits, before and after
-- delivery: the notifiers' outbox, delivery log and dry-run record.
--
-- `msg` numbers a channel's messages; an edit reuses the number of the
-- message it rewrites and a reply names the number it quotes, so the
-- notifier state machine never handles chat ids. `ref` is the chat's own id
-- once delivered (an edit whose message was gone records the replacement's).
CREATE TABLE IF NOT EXISTS notify_outbox (
  id         BIGSERIAL PRIMARY KEY,
  channel    TEXT    NOT NULL,                 -- telegram | qq | onebot | admin
  msg        BIGINT,
  op         TEXT    NOT NULL DEFAULT 'send',  -- send | edit
  reply_msg  BIGINT,                           -- message number to quote
  reply_ext  TEXT,                             -- or a chat message id to quote
  text       TEXT    NOT NULL,
  dedupe_key TEXT,
  event_id   BIGINT,
  created_at BIGINT  NOT NULL,
  -- pending | sending | sent | failed | dry_run | superseded | abandoned
  state      TEXT    NOT NULL DEFAULT 'pending',
  attempts   INTEGER NOT NULL DEFAULT 0,
  next_try   BIGINT  NOT NULL DEFAULT 0,
  ref        TEXT,
  error      TEXT,
  sent_at    BIGINT
);
CREATE UNIQUE INDEX IF NOT EXISTS notify_outbox_dedupe_idx ON notify_outbox (channel, dedupe_key) WHERE dedupe_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS notify_outbox_pending_idx ON notify_outbox (channel, id) WHERE state IN ('pending', 'sending');
CREATE INDEX IF NOT EXISTS notify_outbox_msg_idx ON notify_outbox (channel, msg) WHERE msg IS NOT NULL;
CREATE INDEX IF NOT EXISTS notify_outbox_created_idx ON notify_outbox (created_at);
