-- Self-service: operators sign in with Bangumi, create and manage their own
-- probes, link a Telegram chat for notices, and may let the server hand
-- their OAuth token to their probes. Admins curate error-page signatures.

CREATE TABLE IF NOT EXISTS operators (
  id                BIGSERIAL PRIMARY KEY,
  bgm_user_id       BIGINT  NOT NULL UNIQUE,
  username          TEXT    NOT NULL DEFAULT '',
  nickname          TEXT    NOT NULL DEFAULT '',
  -- Probe ids are `<slug>-<suffix>`.
  slug              TEXT    NOT NULL UNIQUE,
  status            TEXT    NOT NULL DEFAULT 'active', -- active | disabled
  telegram_chat_id  TEXT,
  muted             BOOLEAN NOT NULL DEFAULT FALSE,
  -- Hand the operator's OAuth access token to their v2 probes.
  share_oauth       BOOLEAN NOT NULL DEFAULT FALSE,
  created_at        BIGINT  NOT NULL,
  last_login_at     BIGINT  NOT NULL
);

-- Browser sessions; only the SHA-256 of the cookie value is stored.
CREATE TABLE IF NOT EXISTS sessions (
  token_hash  TEXT   PRIMARY KEY,
  operator_id BIGINT NOT NULL REFERENCES operators (id) ON DELETE CASCADE,
  created_at  BIGINT NOT NULL,
  expires_at  BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS sessions_expires_idx ON sessions (expires_at);

-- Bangumi OAuth tokens, sealed with APP_SECRET_KEY (ChaCha20-Poly1305).
CREATE TABLE IF NOT EXISTS oauth_tokens (
  operator_id   BIGINT PRIMARY KEY REFERENCES operators (id) ON DELETE CASCADE,
  access_token  BYTEA  NOT NULL,
  refresh_token BYTEA  NOT NULL,
  expires_at    BIGINT NOT NULL,
  updated_at    BIGINT NOT NULL
);

-- One-time codes that link a Telegram chat to an operator (`/start <code>`).
CREATE TABLE IF NOT EXISTS tg_link_codes (
  code_hash   TEXT   PRIMARY KEY,
  operator_id BIGINT NOT NULL REFERENCES operators (id) ON DELETE CASCADE,
  expires_at  BIGINT NOT NULL
);

-- Error-page signatures added at runtime, on top of the built-in catalog.
CREATE TABLE IF NOT EXISTS signatures (
  name       TEXT   PRIMARY KEY,
  applies    TEXT   NOT NULL, -- html | json | all
  all_of     JSONB  NOT NULL, -- lowercase substrings, all required
  created_by BIGINT,
  created_at BIGINT NOT NULL
);

-- Direct messages go to a per-row chat.
ALTER TABLE notify_outbox ADD COLUMN IF NOT EXISTS chat TEXT;
