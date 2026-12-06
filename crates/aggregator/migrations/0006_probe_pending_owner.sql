-- An admin may hand a probe to someone who has not signed in yet: the probe
-- keeps their Bangumi user id and becomes theirs at their next sign-in.
ALTER TABLE probes ADD COLUMN IF NOT EXISTS pending_owner_bgm_id BIGINT;
