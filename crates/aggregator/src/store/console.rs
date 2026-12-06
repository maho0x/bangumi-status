//! Operators, sessions, OAuth tokens, console-issued probes and signatures.

use anyhow::Result;
use bgs_proto::console::OperatorEntry;

use super::Store;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OperatorRow {
    pub id: i64,
    pub bgm_user_id: i64,
    pub username: String,
    pub nickname: String,
    pub slug: String,
    pub status: String,
    pub telegram_chat_id: Option<String>,
    pub muted: bool,
    pub share_oauth: bool,
}

/// A probe as the console lists it.
#[derive(Clone, Debug)]
pub struct ProbeRow {
    pub name: String,
    pub region: String,
    pub last_seen: i64,
    pub protocol: Option<i16>,
    pub version: Option<String>,
    pub standing: String,
    pub operator_id: Option<i64>,
    pub operator: Option<String>,
    /// Bangumi user id the probe goes to at their next sign-in.
    pub pending_owner_bgm_id: Option<i64>,
    pub created_at: Option<i64>,
    pub has_token: bool,
}

/// An operator-owned probe, for notices.
#[derive(Clone, Debug)]
pub struct WatchedProbe {
    pub name: String,
    pub last_seen: i64,
    pub version: Option<String>,
    pub protocol: Option<i16>,
    pub chat: String,
}

/// Sealed OAuth tokens.
#[derive(Clone, Debug)]
pub struct SealedTokens {
    pub operator_id: i64,
    pub access: Vec<u8>,
    pub refresh: Vec<u8>,
    pub expires_at: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SignatureRow {
    pub name: String,
    pub applies: String,
    pub all_of: Vec<String>,
}

impl Store {
    // --- Operators ---------------------------------------------------------

    pub async fn operator(&self, id: i64) -> Result<Option<OperatorRow>> {
        Ok(sqlx::query_as!(
            OperatorRow,
            "SELECT id, bgm_user_id, username, nickname, slug, status, telegram_chat_id, muted, share_oauth
             FROM operators WHERE id = $1",
            id
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn operator_by_bgm(&self, bgm_user_id: i64) -> Result<Option<OperatorRow>> {
        Ok(sqlx::query_as!(
            OperatorRow,
            "SELECT id, bgm_user_id, username, nickname, slug, status, telegram_chat_id, muted, share_oauth
             FROM operators WHERE bgm_user_id = $1",
            bgm_user_id
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn operator_by_chat(&self, chat: &str) -> Result<Option<OperatorRow>> {
        Ok(sqlx::query_as!(
            OperatorRow,
            "SELECT id, bgm_user_id, username, nickname, slug, status, telegram_chat_id, muted, share_oauth
             FROM operators WHERE telegram_chat_id = $1",
            chat
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Whether `slug` is unusable for a new operator: taken, or some existing
    /// probe id already lives in its namespace.
    pub async fn slug_taken(&self, slug: &str) -> Result<bool> {
        let prefix = format!("{}-%", slug.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        Ok(sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM operators WHERE slug = $1)
                   OR EXISTS (SELECT 1 FROM probes WHERE name LIKE $2)
                   OR EXISTS (SELECT 1 FROM probe_tokens WHERE probe LIKE $2) AS "taken!""#,
            slug,
            prefix
        )
        .fetch_one(&self.pool)
        .await?)
    }

    /// Registers an operator. `share_oauth` is the initial "hand my OAuth
    /// token to my probes" setting.
    pub async fn insert_operator(
        &self,
        bgm_user_id: i64,
        username: &str,
        nickname: &str,
        slug: &str,
        share_oauth: bool,
        now: i64,
    ) -> Result<OperatorRow> {
        Ok(sqlx::query_as!(
            OperatorRow,
            "INSERT INTO operators (bgm_user_id, username, nickname, slug, share_oauth, created_at, last_login_at)
             VALUES ($1, $2, $3, $4, $5, $6, $6)
             RETURNING id, bgm_user_id, username, nickname, slug, status, telegram_chat_id, muted, share_oauth",
            bgm_user_id,
            username,
            nickname,
            slug,
            share_oauth,
            now
        )
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn touch_operator(&self, id: i64, username: &str, nickname: &str, now: i64) -> Result<()> {
        sqlx::query!(
            "UPDATE operators SET username = $2, nickname = $3, last_login_at = $4 WHERE id = $1",
            id,
            username,
            nickname,
            now
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn update_operator_settings(
        &self,
        id: i64,
        muted: Option<bool>,
        share_oauth: Option<bool>,
    ) -> Result<()> {
        sqlx::query!(
            "UPDATE operators SET muted = COALESCE($2, muted), share_oauth = COALESCE($3, share_oauth) WHERE id = $1",
            id,
            muted,
            share_oauth
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_operator_status(&self, id: i64, status: &str) -> Result<()> {
        sqlx::query!("UPDATE operators SET status = $2 WHERE id = $1", id, status).execute(&self.pool).await?;
        if status != "active" {
            sqlx::query!("DELETE FROM sessions WHERE operator_id = $1", id).execute(&self.pool).await?;
        }
        Ok(())
    }

    /// Links a Telegram chat to one operator (a chat serves one operator).
    pub async fn link_telegram(&self, id: i64, chat: &str) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query!("UPDATE operators SET telegram_chat_id = NULL WHERE telegram_chat_id = $1", chat)
            .execute(&mut *tx)
            .await?;
        sqlx::query!("UPDATE operators SET telegram_chat_id = $2 WHERE id = $1", id, chat).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn unlink_telegram(&self, chat: &str) -> Result<()> {
        sqlx::query!("UPDATE operators SET telegram_chat_id = NULL WHERE telegram_chat_id = $1", chat)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_operators(&self) -> Result<Vec<OperatorEntry>> {
        let rows = sqlx::query!(
            r#"SELECT o.id, o.bgm_user_id, o.slug, o.nickname, o.status, o.telegram_chat_id IS NOT NULL AS "linked!",
                      o.created_at, (SELECT COUNT(*) FROM probes p WHERE p.operator_id = o.id AND p.standing <> 'disabled') AS "probes!"
               FROM operators o ORDER BY o.id"#
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| OperatorEntry {
                id: r.id,
                bgm_user_id: r.bgm_user_id,
                slug: r.slug,
                nickname: r.nickname,
                status: r.status,
                probes: r.probes,
                telegram_linked: r.linked,
                created_at: r.created_at,
            })
            .collect())
    }

    // --- Sessions and link codes --------------------------------------------

    pub async fn create_session(&self, token_hash: &str, operator_id: i64, now: i64, expires_at: i64) -> Result<()> {
        sqlx::query!(
            "INSERT INTO sessions (token_hash, operator_id, created_at, expires_at) VALUES ($1, $2, $3, $4)",
            token_hash,
            operator_id,
            now,
            expires_at
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The active operator behind a live session.
    pub async fn session_operator(&self, token_hash: &str, now: i64) -> Result<Option<OperatorRow>> {
        Ok(sqlx::query_as!(
            OperatorRow,
            "SELECT o.id, o.bgm_user_id, o.username, o.nickname, o.slug, o.status, o.telegram_chat_id, o.muted, o.share_oauth
             FROM sessions s JOIN operators o ON o.id = s.operator_id
             WHERE s.token_hash = $1 AND s.expires_at > $2 AND o.status = 'active'",
            token_hash,
            now
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn delete_session(&self, token_hash: &str) -> Result<()> {
        sqlx::query!("DELETE FROM sessions WHERE token_hash = $1", token_hash).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn purge_sessions(&self, now: i64) -> Result<()> {
        sqlx::query!("DELETE FROM sessions WHERE expires_at <= $1", now).execute(&self.pool).await?;
        sqlx::query!("DELETE FROM tg_link_codes WHERE expires_at <= $1", now).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn create_link_code(&self, code_hash: &str, operator_id: i64, expires_at: i64) -> Result<()> {
        sqlx::query!(
            "INSERT INTO tg_link_codes (code_hash, operator_id, expires_at) VALUES ($1, $2, $3)",
            code_hash,
            operator_id,
            expires_at
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Consumes a link code.
    pub async fn take_link_code(&self, code_hash: &str, now: i64) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar!(
            "DELETE FROM tg_link_codes WHERE code_hash = $1 AND expires_at > $2 RETURNING operator_id",
            code_hash,
            now
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    // --- OAuth ---------------------------------------------------------------

    pub async fn save_oauth(&self, t: &SealedTokens, now: i64) -> Result<()> {
        sqlx::query!(
            "INSERT INTO oauth_tokens (operator_id, access_token, refresh_token, expires_at, updated_at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (operator_id) DO UPDATE SET access_token = EXCLUDED.access_token,
               refresh_token = EXCLUDED.refresh_token, expires_at = EXCLUDED.expires_at, updated_at = EXCLUDED.updated_at",
            t.operator_id,
            t.access,
            t.refresh,
            t.expires_at,
            now
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn oauth(&self, operator_id: i64) -> Result<Option<SealedTokens>> {
        Ok(sqlx::query_as!(
            SealedTokens,
            "SELECT operator_id, access_token AS access, refresh_token AS refresh, expires_at
             FROM oauth_tokens WHERE operator_id = $1",
            operator_id
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn delete_oauth(&self, operator_id: i64) -> Result<()> {
        sqlx::query!("DELETE FROM oauth_tokens WHERE operator_id = $1", operator_id).execute(&self.pool).await?;
        Ok(())
    }

    /// Tokens expiring before `before`, for refresh.
    pub async fn oauth_expiring(&self, before: i64) -> Result<Vec<SealedTokens>> {
        Ok(sqlx::query_as!(
            SealedTokens,
            "SELECT operator_id, access_token AS access, refresh_token AS refresh, expires_at
             FROM oauth_tokens WHERE expires_at < $1",
            before
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// The tokens a probe may be handed: its operator is active and opted in.
    pub async fn probe_oauth(&self, probe: &str) -> Result<Option<SealedTokens>> {
        Ok(sqlx::query_as!(
            SealedTokens,
            "SELECT t.operator_id, t.access_token AS access, t.refresh_token AS refresh, t.expires_at
             FROM probes p JOIN operators o ON o.id = p.operator_id JOIN oauth_tokens t ON t.operator_id = o.id
             WHERE p.name = $1 AND o.share_oauth AND o.status = 'active'",
            probe
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    // --- Probes --------------------------------------------------------------

    /// Probes for the console: an operator's own, or every probe.
    pub async fn console_probes(&self, operator_id: Option<i64>) -> Result<Vec<ProbeRow>> {
        Ok(sqlx::query_as!(
            ProbeRow,
            r#"SELECT p.name, p.region, p.last_seen, p.protocol, p.version, p.standing, p.operator_id,
                      o.slug AS "operator?", p.pending_owner_bgm_id, p.created_at,
                      EXISTS (SELECT 1 FROM probe_tokens t WHERE t.probe = p.name AND t.revoked_at IS NULL) AS "has_token!"
               FROM probes p LEFT JOIN operators o ON o.id = p.operator_id
               WHERE $1::bigint IS NULL OR p.operator_id = $1
               ORDER BY p.standing = 'disabled', p.name"#,
            operator_id
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn probe_row(&self, name: &str) -> Result<Option<ProbeRow>> {
        Ok(sqlx::query_as!(
            ProbeRow,
            r#"SELECT p.name, p.region, p.last_seen, p.protocol, p.version, p.standing, p.operator_id,
                      o.slug AS "operator?", p.pending_owner_bgm_id, p.created_at,
                      EXISTS (SELECT 1 FROM probe_tokens t WHERE t.probe = p.name AND t.revoked_at IS NULL) AS "has_token!"
               FROM probes p LEFT JOIN operators o ON o.id = p.operator_id WHERE p.name = $1"#,
            name
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Probes counted against an operator's quota.
    pub async fn count_probes(&self, operator_id: i64) -> Result<i64> {
        Ok(sqlx::query_scalar!(
            r#"SELECT COUNT(*) AS "n!" FROM probes WHERE operator_id = $1 AND standing <> 'disabled'"#,
            operator_id
        )
        .fetch_one(&self.pool)
        .await?)
    }

    /// Registers a new probe on probation with its first token. `false` when
    /// the id is already in use.
    pub async fn create_probe(
        &self,
        name: &str,
        region: &str,
        operator_id: i64,
        token_hash: &str,
        now: i64,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let used = sqlx::query_scalar!(r#"SELECT EXISTS (SELECT 1 FROM probe_tokens WHERE probe = $1) AS "x!""#, name)
            .fetch_one(&mut *tx)
            .await?;
        let inserted = sqlx::query!(
            "INSERT INTO probes (name, region, last_seen, standing, operator_id, created_at)
             VALUES ($1, $2, 0, 'probation', $3, $4) ON CONFLICT (name) DO NOTHING",
            name,
            region,
            operator_id,
            now
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if used || inserted == 0 {
            return Ok(false);
        }
        sqlx::query!(
            "INSERT INTO probe_tokens (token_hash, probe, operator_id, created_at) VALUES ($1, $2, $3, $4)",
            token_hash,
            name,
            operator_id,
            now
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Revokes a probe's tokens and issues a new one.
    pub async fn rotate_token(&self, name: &str, operator_id: Option<i64>, token_hash: &str, now: i64) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query!("UPDATE probe_tokens SET revoked_at = $2 WHERE probe = $1 AND revoked_at IS NULL", name, now)
            .execute(&mut *tx)
            .await?;
        sqlx::query!(
            "INSERT INTO probe_tokens (token_hash, probe, operator_id, created_at) VALUES ($1, $2, $3, $4)",
            token_hash,
            name,
            operator_id,
            now
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Revokes a probe's tokens and stops it voting. History is kept.
    pub async fn retire_probe(&self, name: &str, now: i64) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query!("UPDATE probe_tokens SET revoked_at = $2 WHERE probe = $1 AND revoked_at IS NULL", name, now)
            .execute(&mut *tx)
            .await?;
        sqlx::query!("UPDATE probes SET standing = 'disabled' WHERE name = $1", name).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn set_probe_standing(&self, name: &str, standing: &str) -> Result<()> {
        sqlx::query!("UPDATE probes SET standing = $2 WHERE name = $1", name, standing).execute(&self.pool).await?;
        Ok(())
    }

    /// Sets (or clears) a probe's owner, dropping any pending hand-over.
    pub async fn set_probe_operator(&self, name: &str, operator_id: Option<i64>) -> Result<()> {
        sqlx::query!(
            "UPDATE probes SET operator_id = $2, pending_owner_bgm_id = NULL WHERE name = $1",
            name,
            operator_id
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Promises a probe to a Bangumi user who has not signed in yet; it has
    /// no owner until they do.
    pub async fn set_probe_pending_owner(&self, name: &str, bgm_user_id: i64) -> Result<()> {
        sqlx::query!(
            "UPDATE probes SET operator_id = NULL, pending_owner_bgm_id = $2 WHERE name = $1",
            name,
            bgm_user_id
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Hands an operator the probes promised to their Bangumi user id.
    pub async fn claim_pending_probes(&self, operator_id: i64, bgm_user_id: i64) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar!(
            "UPDATE probes SET operator_id = $1, pending_owner_bgm_id = NULL
             WHERE pending_owner_bgm_id = $2 RETURNING name",
            operator_id,
            bgm_user_id
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// The Telegram chat of a probe's operator, unless muted or unlinked.
    pub async fn probe_chat(&self, probe: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar!(
            r#"SELECT o.telegram_chat_id AS "chat!" FROM probes p JOIN operators o ON o.id = p.operator_id
               WHERE p.name = $1 AND o.telegram_chat_id IS NOT NULL AND NOT o.muted AND o.status = 'active'"#,
            probe
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Operator-owned probes whose operators take notices.
    pub async fn watched_probes(&self) -> Result<Vec<WatchedProbe>> {
        Ok(sqlx::query_as!(
            WatchedProbe,
            r#"SELECT p.name, p.last_seen, p.version, p.protocol, o.telegram_chat_id AS "chat!"
               FROM probes p JOIN operators o ON o.id = p.operator_id
               WHERE p.standing <> 'disabled' AND o.telegram_chat_id IS NOT NULL AND NOT o.muted AND o.status = 'active'"#
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// Probes on probation registered before `before`.
    pub async fn probation_probes(&self, before: i64) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar!(
            "SELECT name FROM probes WHERE standing = 'probation' AND COALESCE(created_at, 0) <= $1",
            before
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// Per probe since `since`: how many checks met a clear verdict among
    /// the other voting probes (same component and minute, at least two of
    /// them, no tie), and the share that agreed with it.
    pub async fn agreement(&self, since: i64) -> Result<Vec<(String, i64, f64)>> {
        let rows = sqlx::query!(
            r#"
WITH c AS (
  SELECT k.probe, k.domain, k.kind, k.ts / 60 AS m,
         (CASE WHEN k.evidence IS NULL THEN k.status = 'ok' ELSE k.evidence = 'ok' END)::int AS good,
         (p.standing = 'active')::int AS voter
  FROM checks k JOIN probes p ON p.name = k.probe
  WHERE k.ts >= $1 AND k.region <> 'cn'
    AND CASE WHEN k.evidence IS NULL THEN k.status IN ('ok', 'degraded', 'down') ELSE k.evidence <> 'abstain' END
), t AS (
  SELECT probe, good, SUM(good * voter) OVER w - good * voter AS others_good, SUM(voter) OVER w - voter AS others
  FROM c WINDOW w AS (PARTITION BY domain, kind, m)
)
SELECT probe AS "probe!", COUNT(*) AS "n!",
       AVG(CASE WHEN (others_good * 2 > others)::int = good THEN 1.0 ELSE 0.0 END)::float8 AS "rate!"
FROM t WHERE others >= 2 AND others_good * 2 <> others GROUP BY probe"#,
            since
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|r| (r.probe, r.n, r.rate)).collect())
    }

    // --- Signatures -----------------------------------------------------------

    pub async fn signatures(&self) -> Result<Vec<SignatureRow>> {
        let rows =
            sqlx::query!("SELECT name, applies, all_of FROM signatures ORDER BY name").fetch_all(&self.pool).await?;
        Ok(rows
            .into_iter()
            .map(|r| SignatureRow {
                name: r.name,
                applies: r.applies,
                all_of: serde_json::from_value(r.all_of).unwrap_or_default(),
            })
            .collect())
    }

    pub async fn upsert_signature(&self, s: &SignatureRow, by: i64, now: i64) -> Result<()> {
        sqlx::query!(
            "INSERT INTO signatures (name, applies, all_of, created_by, created_at) VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (name) DO UPDATE SET applies = EXCLUDED.applies, all_of = EXCLUDED.all_of",
            s.name,
            s.applies,
            serde_json::to_value(&s.all_of)?,
            by,
            now
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn delete_signature(&self, name: &str) -> Result<bool> {
        Ok(sqlx::query!("DELETE FROM signatures WHERE name = $1", name).execute(&self.pool).await?.rows_affected() > 0)
    }
}
