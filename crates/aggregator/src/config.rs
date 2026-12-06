//! Environment configuration. Every variable the Go aggregator read keeps its
//! name and meaning; new ones are documented where they are read.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};

#[derive(Clone, Debug, Default)]
pub struct Config {
    pub addr: String,
    pub db_dsn: String,
    /// Public base URL, e.g. `https://bgm-status.ry.mk`. Used for links in
    /// messages and OAuth redirects.
    pub public_url: String,

    /// Legacy single shared ingest token: accepts any probe id.
    pub ingest_secret: Option<String>,
    /// Third-party tokens, each bound to a probe-id prefix.
    pub token_prefixes: Vec<(String, String)>,

    pub telegram_token: Option<String>,
    pub telegram_chat_id: Option<String>,

    /// QQ official bot. The secret alone mounts the webhook that logs
    /// `group_openid`; alerts need all three.
    pub qq_app_id: Option<String>,
    pub qq_app_secret: Option<String>,
    pub qq_group_openid: Option<String>,

    /// SnowLuma / OneBot v11 over HTTP (+ WebSocket for mentions).
    pub onebot_url: Option<String>,
    pub onebot_ws_url: Option<String>,
    pub onebot_token: Option<String>,
    pub onebot_group_id: Option<i64>,
    pub onebot_admin_chat_id: Option<String>,

    /// Render notifications into the outbox but never send them.
    pub notify_dry_run: bool,

    pub wiki_stats_url: String,
    pub wiki_stats_interval: Duration,
    pub wiki_topics_url: String,
    pub wiki_topics_interval: Duration,
    pub bangumi_user_agent: String,
    pub bangumi_cookie: Option<String>,

    pub status_cache_path: Option<PathBuf>,

    /// Bangumi OAuth app for the operator console.
    pub oauth_client_id: Option<String>,
    pub oauth_client_secret: Option<String>,
    /// Bangumi user ids with admin rights in the console.
    pub admin_bgm_user_ids: Vec<i64>,
    /// 32-byte key (hex) encrypting stored OAuth tokens.
    pub app_secret_key: Option<[u8; 32]>,

    /// URL of the newest signed probe release manifest (JSON
    /// `bgs_proto::v2::Release`), offered to probes for self-update.
    pub probe_release_url: Option<String>,
}

impl Config {
    pub fn from_env(addr: String, db_dsn: String) -> Result<Self> {
        let token_prefixes =
            parse_token_prefixes(&var("INGEST_SECRETS").unwrap_or_default()).context("parse INGEST_SECRETS")?;
        let c = Config {
            addr,
            db_dsn,
            public_url: var("PUBLIC_URL")
                .unwrap_or_else(|| "https://bgm-status.ry.mk".into())
                .trim_end_matches('/')
                .into(),
            ingest_secret: var("INGEST_SECRET"),
            token_prefixes,
            telegram_token: var("TELEGRAM_BOT_TOKEN"),
            telegram_chat_id: var("TELEGRAM_CHAT_ID"),
            qq_app_id: var("QQ_BOT_APPID"),
            qq_app_secret: var("QQ_BOT_SECRET"),
            qq_group_openid: var("QQ_GROUP_OPENID"),
            onebot_url: var("ONEBOT_HTTP_URL"),
            onebot_ws_url: var("ONEBOT_WS_URL"),
            onebot_token: var("ONEBOT_ACCESS_TOKEN"),
            onebot_group_id: None,
            onebot_admin_chat_id: var("ONEBOT_ADMIN_CHAT_ID"),
            notify_dry_run: matches!(var("NOTIFY_DRY_RUN").as_deref(), Some("1" | "true" | "yes")),
            wiki_stats_url: var("WIKI_STATS_URL").unwrap_or_else(|| "https://chii.in/wiki/stats".into()),
            wiki_stats_interval: duration("WIKI_STATS_INTERVAL", Duration::from_secs(3600), Duration::from_secs(300)),
            wiki_topics_url: var("WIKI_TOPICS_URL")
                .unwrap_or_else(|| "https://next.bgm.tv/p1/groups/wiki/topics?limit=20".into()),
            wiki_topics_interval: duration("WIKI_TOPICS_INTERVAL", Duration::from_secs(30), Duration::from_secs(30)),
            bangumi_user_agent: var("BGM_USER_AGENT")
                .unwrap_or_else(|| "BangumiStatus/2.0 (+https://bgm-status.ry.mk)".into()),
            bangumi_cookie: cookie_from_env(),
            status_cache_path: Some(
                var("STATUS_CACHE_PATH").unwrap_or_else(|| "/var/lib/bangumi-status/status-cache.json".into()).into(),
            ),
            oauth_client_id: var("BGM_OAUTH_CLIENT_ID"),
            oauth_client_secret: var("BGM_OAUTH_CLIENT_SECRET"),
            admin_bgm_user_ids: var("ADMIN_BGM_USER_IDS")
                .unwrap_or_default()
                .split([',', ' ', ';'])
                .filter(|s| !s.is_empty())
                .map(|s| s.parse().with_context(|| format!("ADMIN_BGM_USER_IDS: bad id {s:?}")))
                .collect::<Result<_>>()?,
            app_secret_key: match var("APP_SECRET_KEY") {
                None => None,
                Some(hex) => {
                    let bytes = hex::decode(hex.trim()).context("APP_SECRET_KEY must be hex")?;
                    Some(
                        bytes
                            .try_into()
                            .map_err(|_| anyhow::anyhow!("APP_SECRET_KEY must be 32 bytes (64 hex chars)"))?,
                    )
                }
            },
            probe_release_url: var("PROBE_RELEASE_URL"),
        };
        c.validate_onebot()
    }

    fn validate_onebot(mut self) -> Result<Self> {
        let group = var("ONEBOT_GROUP_ID");
        if self.onebot_url.is_none() {
            if self.onebot_token.is_some() || self.onebot_admin_chat_id.is_some() || group.is_some() {
                bail!("ONEBOT_HTTP_URL is required with OneBot settings");
            }
        } else {
            let url = self.onebot_url.as_deref().unwrap_or_default();
            let ok = (url.starts_with("http://") || url.starts_with("https://"))
                && !url.contains('@')
                && !url.contains('?')
                && !url.contains('#')
                && url.split("://").nth(1).is_some_and(|h| !h.is_empty());
            if !ok {
                bail!("ONEBOT_HTTP_URL must be an HTTP(S) URL without credentials, query, or fragment");
            }
            if self.onebot_token.is_none() {
                bail!("ONEBOT_ACCESS_TOKEN is required with ONEBOT_HTTP_URL");
            }
            if let Some(raw) = group {
                match raw.parse::<i64>() {
                    Ok(id) if id > 0 => self.onebot_group_id = Some(id),
                    _ => bail!("ONEBOT_GROUP_ID must be a positive QQ group number (not group_openid)"),
                }
            }
            if self.onebot_admin_chat_id.is_some() && self.telegram_token.is_none() {
                bail!("TELEGRAM_BOT_TOKEN is required with ONEBOT_ADMIN_CHAT_ID");
            }
        }
        if self.ingest_secret.is_none() && self.token_prefixes.is_empty() {
            bail!("INGEST_SECRET or INGEST_SECRETS env var is required");
        }
        if self.db_dsn.is_empty() {
            bail!("DB_DSN env var or --db-dsn flag is required");
        }
        Ok(self)
    }
}

/// A trimmed, non-empty environment variable.
pub fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn duration(name: &str, fallback: Duration, floor: Duration) -> Duration {
    let Some(raw) = var(name) else { return fallback };
    match parse_go_duration(&raw) {
        Some(d) if d >= floor => d,
        _ => {
            tracing::warn!(env = name, value = raw, ?fallback, "invalid duration, using default");
            fallback
        }
    }
}

/// Parses the Go duration subset people actually write: `90s`, `5m`, `1h30m`.
pub fn parse_go_duration(s: &str) -> Option<Duration> {
    let mut total = 0f64;
    let mut num = String::new();
    let mut chars = s.chars().peekable();
    let mut any = false;
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() || c == '.' {
            num.push(c);
            continue;
        }
        let mut unit = c.to_string();
        if c == 'm' && chars.peek() == Some(&'s') {
            unit.push(chars.next()?);
        }
        let n: f64 = num.parse().ok()?;
        num.clear();
        total += n * match unit.as_str() {
            "h" => 3600.0,
            "m" => 60.0,
            "s" => 1.0,
            "ms" => 0.001,
            _ => return None,
        };
        any = true;
    }
    (any && num.is_empty()).then(|| Duration::from_secs_f64(total))
}

/// `BGM_COOKIE`, or the header built from a browser export in
/// `BGM_COOKIE_JSON` (`[{"name": .., "value": ..}, ..]`).
pub fn cookie_from_env() -> Option<String> {
    if let Some(c) = var("BGM_COOKIE") {
        return Some(c);
    }
    let raw = var("BGM_COOKIE_JSON")?;
    #[derive(serde::Deserialize)]
    struct C {
        #[serde(alias = "Name")]
        name: String,
        #[serde(alias = "Value")]
        value: String,
    }
    match serde_json::from_str::<Vec<C>>(&raw) {
        Ok(cs) => {
            let s =
                cs.iter().filter(|c| !c.name.is_empty()).map(|c| format!("{}={}", c.name, c.value)).collect::<Vec<_>>();
            (!s.is_empty()).then(|| s.join("; "))
        }
        Err(err) => {
            tracing::warn!(%err, "ignoring invalid BGM_COOKIE_JSON");
            None
        }
    }
}

/// Parses `token1:prefix1;token2:prefix2`. Prefixes must be non-empty (an
/// empty one could impersonate the maintainer) and must not prefix each other
/// (one operator's namespace would contain another's).
pub fn parse_token_prefixes(raw: &str) -> Result<Vec<(String, String)>> {
    let mut out: Vec<(String, String)> = Vec::new();
    for group in raw.split(';').map(str::trim).filter(|g| !g.is_empty()) {
        let Some((tok, prefix)) = group.split_once(':') else { bail!("invalid group {group:?} (want token:prefix)") };
        let (tok, prefix) = (tok.trim(), prefix.trim());
        if tok.is_empty() || prefix.is_empty() {
            bail!("invalid group {group:?} (want token:prefix)");
        }
        if out.iter().any(|(t, _)| t == tok) {
            bail!("duplicate token entry");
        }
        out.push((tok.into(), prefix.into()));
    }
    for (ta, pa) in &out {
        for (tb, pb) in &out {
            if ta != tb && pb.starts_with(pa.as_str()) {
                bail!("prefix {pa:?} overlaps {pb:?} (one operator's namespace contains another)");
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_prefixes() {
        let p = parse_token_prefixes(" a:alice- ; b:bob-;").unwrap();
        assert_eq!(p, [("a".into(), "alice-".into()), ("b".into(), "bob-".into())]);
        assert!(parse_token_prefixes("a:x-;b:x-y").is_err());
        assert!(parse_token_prefixes("a:").is_err());
        assert!(parse_token_prefixes("a:x;a:y").is_err());
        assert!(parse_token_prefixes("").unwrap().is_empty());
    }

    #[test]
    fn go_durations() {
        assert_eq!(parse_go_duration("90s"), Some(Duration::from_secs(90)));
        assert_eq!(parse_go_duration("1h30m"), Some(Duration::from_secs(5400)));
        assert_eq!(parse_go_duration("500ms"), Some(Duration::from_millis(500)));
        assert_eq!(parse_go_duration("5"), None);
        assert_eq!(parse_go_duration("5x"), None);
    }
}
