//! Emoji reactions, live for 24 h: every click refreshes its row's window.

use std::collections::{HashMap, HashSet};

use anyhow::Result;

use super::Store;

impl Store {
    /// Active reactions per emoji id. Not user-specific, so cacheable.
    pub async fn reaction_counts(&self) -> Result<HashMap<i64, i64>> {
        let rows = sqlx::query!(
            r#"SELECT emoji_id::bigint AS "id!", SUM(count)::bigint AS "count!" FROM reactions
               WHERE created_at > NOW() - INTERVAL '24 hours' GROUP BY emoji_id"#
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|r| (r.id, r.count)).collect())
    }

    /// Emoji ids `user_id` has active reactions on.
    pub async fn user_reactions(&self, user_id: &str) -> Result<HashSet<i64>> {
        if user_id.is_empty() {
            return Ok(HashSet::new());
        }
        let ids = sqlx::query_scalar!(
            r#"SELECT emoji_id::bigint AS "id!" FROM reactions
               WHERE user_id = $1 AND created_at > NOW() - INTERVAL '24 hours'"#,
            user_id
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(ids.into_iter().collect())
    }

    pub async fn add_reaction(&self, emoji_id: i16, user_id: &str, ip: &str) -> Result<()> {
        sqlx::query!(
            r#"INSERT INTO reactions (emoji_id, user_id, ip, count) VALUES ($1, $2, $3, 1)
               ON CONFLICT (emoji_id, user_id)
               DO UPDATE SET count = reactions.count + 1, created_at = NOW(), ip = EXCLUDED.ip"#,
            emoji_id,
            user_id,
            ip
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Housekeeping only: reads already ignore expired rows.
    pub async fn purge_reactions(&self) -> Result<()> {
        sqlx::query!("DELETE FROM reactions WHERE created_at <= NOW() - INTERVAL '24 hours'")
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
