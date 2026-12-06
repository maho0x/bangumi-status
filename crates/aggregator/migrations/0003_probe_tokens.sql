-- Console-issued probe tokens. Only the SHA-256 of a token is stored; the
-- token itself is shown once, when it is created.
CREATE TABLE IF NOT EXISTS probe_tokens (
  token_hash  TEXT   PRIMARY KEY,
  probe       TEXT   NOT NULL,
  operator_id BIGINT,
  created_at  BIGINT NOT NULL,
  revoked_at  BIGINT
);
CREATE INDEX IF NOT EXISTS probe_tokens_probe_idx ON probe_tokens (probe);
