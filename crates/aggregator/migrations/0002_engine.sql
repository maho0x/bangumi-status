-- v2 engine. Additive only: the Go aggregator keeps working against this
-- schema, which is what makes it a rollback target during the cutover.

-- checks: the facts the engine classified, next to the Go-compatible status.
-- NULL on rows the Go aggregator wrote. Adding nullable columns without a
-- default is a catalog-only change, even on the partitioned table.
ALTER TABLE checks ADD COLUMN IF NOT EXISTS source        SMALLINT; -- 1 = v1 probe, 2 = v2 probe
ALTER TABLE checks ADD COLUMN IF NOT EXISTS evidence      TEXT;     -- bgs_core::evidence::Class
ALTER TABLE checks ADD COLUMN IF NOT EXISTS signature     TEXT;
ALTER TABLE checks ADD COLUMN IF NOT EXISTS ttfb_ms       INTEGER;
ALTER TABLE checks ADD COLUMN IF NOT EXISTS probe_version TEXT;
ALTER TABLE checks ADD COLUMN IF NOT EXISTS cred_fp       TEXT;

-- probes: protocol, version and standing (only active probes vote).
ALTER TABLE probes ADD COLUMN IF NOT EXISTS standing    TEXT NOT NULL DEFAULT 'active';
ALTER TABLE probes ADD COLUMN IF NOT EXISTS protocol    SMALLINT;
ALTER TABLE probes ADD COLUMN IF NOT EXISTS version     TEXT;
ALTER TABLE probes ADD COLUMN IF NOT EXISTS build       TEXT;
ALTER TABLE probes ADD COLUMN IF NOT EXISTS operator_id BIGINT;
ALTER TABLE probes ADD COLUMN IF NOT EXISTS created_at  BIGINT;

-- incidents: engine-written rows carry their type, reason and resolution.
-- While an incident is open, end_ts tracks the last failing evaluation and
-- resolved_ts is NULL. Rows the Go walk wrote have source = 'walk'.
ALTER TABLE incidents ADD COLUMN IF NOT EXISTS id          BIGSERIAL;
ALTER TABLE incidents ADD COLUMN IF NOT EXISTS type        TEXT;
ALTER TABLE incidents ADD COLUMN IF NOT EXISTS reason      TEXT;
ALTER TABLE incidents ADD COLUMN IF NOT EXISTS resolved_ts BIGINT;
ALTER TABLE incidents ADD COLUMN IF NOT EXISTS source      TEXT NOT NULL DEFAULT 'walk';
CREATE UNIQUE INDEX IF NOT EXISTS incidents_id_idx ON incidents (id);
CREATE INDEX IF NOT EXISTS incidents_open_idx ON incidents (domain, kind) WHERE resolved_ts IS NULL AND source = 'engine';

-- The engine's full per-component state, so a restart resumes exactly.
CREATE TABLE IF NOT EXISTS component_state (
  domain     TEXT   NOT NULL,
  kind       TEXT   NOT NULL,
  state      JSONB  NOT NULL,
  updated_at BIGINT NOT NULL,
  PRIMARY KEY (domain, kind)
);

-- Every engine transition, in order. Notifications are planned from these.
CREATE TABLE IF NOT EXISTS incident_events (
  id                BIGSERIAL PRIMARY KEY,
  ts                BIGINT NOT NULL,
  domain            TEXT   NOT NULL,
  kind              TEXT   NOT NULL,
  event             TEXT   NOT NULL,
  incident_type     TEXT,
  incident_start_ts BIGINT,
  status            TEXT,
  probe             TEXT,
  detail            JSONB  NOT NULL DEFAULT '{}'::jsonb
);
CREATE INDEX IF NOT EXISTS incident_events_ts_idx ON incident_events (ts DESC);

-- Periods without enough conclusive probes; excluded from nothing yet, kept
-- for diagnosis and future uptime accounting.
CREATE TABLE IF NOT EXISTS coverage_gaps (
  domain   TEXT   NOT NULL,
  kind     TEXT   NOT NULL,
  start_ts BIGINT NOT NULL,
  end_ts   BIGINT,
  PRIMARY KEY (domain, kind, start_ts)
);
