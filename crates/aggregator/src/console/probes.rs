//! Probe self-service shared by the web console and the Telegram bot.

use bgs_core::engine::Standing;
use bgs_core::region;
use bgs_proto::console::{ConsoleProbe, IssuedToken, ProbeIssue};
use bgs_proto::v2::Credential;
use bgs_proto::{DEFAULT_AGG_URL, PROBE_TOKEN_PREFIX};

use crate::auth::hash_token;
use crate::http::App;
use crate::now;
use crate::store::{OperatorRow, ProbeRow};

/// A probe heartbeat older than this reads as offline.
pub const ONLINE_WITHIN: i64 = 180;

/// A refusal shown to the operator.
#[derive(Debug)]
pub enum Error {
    Invalid(String),
    Forbidden(String),
    NotFound,
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Error::Internal(e)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Invalid(m) | Error::Forbidden(m) => f.write_str(m),
            Error::NotFound => f.write_str("没有这个探针"),
            Error::Internal(_) => f.write_str("内部错误，请稍后再试"),
        }
    }
}

/// `[a-z0-9-]`, 1–32 characters, no leading or trailing dash.
pub fn valid_suffix(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

/// A 256-bit probe token.
pub fn new_token() -> String {
    format!("{PROBE_TOKEN_PREFIX}{}", hex::encode(rand::random::<[u8; 32]>()))
}

/// Whether a probe id falls inside a legacy third-party token's namespace.
pub fn in_legacy_namespace(app: &App, id: &str) -> bool {
    app.cfg.token_prefixes.iter().any(|(_, p)| id.starts_with(p.as_str()))
}

/// The commands that install a probe holding `token`. The token alone names
/// the probe and its region; `AGG_URL` appears only when this aggregator is
/// not the one probes default to.
pub fn issued(app: &App, probe: &str, region: &str, token: String, now: i64) -> IssuedToken {
    let url = &app.cfg.public_url;
    let custom = url != DEFAULT_AGG_URL;
    let agg_env = if custom { format!("AGG_URL={url}\n") } else { String::new() };
    let agg_docker = if custom { format!(" -e AGG_URL={url}") } else { String::new() };
    IssuedToken {
        probe: probe.into(),
        region: region.into(),
        // The script served here already defaults to this aggregator.
        install: format!("curl -fsSL {url}/install-probe.sh | sudo PROBE_TOKEN={token} bash"),
        env: format!("{agg_env}PROBE_TOKEN={token}\n"),
        docker: format!(
            "docker run -d --name bgs-probe --restart unless-stopped{agg_docker} -e PROBE_TOKEN={token} {}",
            app.cfg.probe_image
        ),
        token,
        issued_at: now,
    }
}

/// How many `<region>-<n>` names a probe created without one may try.
const AUTO_NAMES: u32 = 50;

/// The suffixes tried, in order, for a probe created without a name.
pub fn auto_suffixes(region: &str) -> impl Iterator<Item = String> + '_ {
    (1..=AUTO_NAMES).map(move |n| format!("{region}-{n}"))
}

/// Registers `<slug>-<suffix>` on probation and issues its token. An empty
/// suffix takes the first free `<region>-<n>`.
pub async fn create(app: &App, op: &OperatorRow, suffix: &str, region_in: &str) -> Result<IssuedToken, Error> {
    let suffix = suffix.trim().to_ascii_lowercase();
    if !suffix.is_empty() && !valid_suffix(&suffix) {
        return Err(Error::Invalid("名称后缀只能包含小写字母、数字和 -，长度 1–32".into()));
    }
    let Some(region) = region::normalize(region_in) else {
        return Err(Error::Invalid("地区必须是 ISO 3166-1 两位国家代码，例如 jp、us、de".into()));
    };
    let admin = app.cfg.admin_bgm_user_ids.contains(&op.bgm_user_id);
    if !admin && app.store.count_probes(op.id).await? >= app.cfg.max_probes_per_operator {
        return Err(Error::Forbidden(format!("每位运营者最多 {} 个探针", app.cfg.max_probes_per_operator)));
    }
    let token = new_token();
    let now = now();
    let name = if suffix.is_empty() {
        let mut created = None;
        for s in auto_suffixes(&region) {
            let name = format!("{}-{s}", op.slug);
            if !in_legacy_namespace(app, &name)
                && app.store.create_probe(&name, &region, op.id, &hash_token(&token), now).await?
            {
                created = Some(name);
                break;
            }
        }
        created.ok_or_else(|| Error::Invalid("没有可用的自动名称，请自己填一个".into()))?
    } else {
        let name = format!("{}-{suffix}", op.slug);
        if in_legacy_namespace(app, &name) {
            return Err(Error::Invalid("这个名称与已有探针的命名空间冲突".into()));
        }
        if !app.store.create_probe(&name, &region, op.id, &hash_token(&token), now).await? {
            return Err(Error::Invalid(format!("探针 {name} 已存在")));
        }
        name
    };
    app.monitor.set_standing(&name, Standing::Probation);
    tracing::info!(probe = name, operator = op.slug, "probe created");
    Ok(issued(app, &name, &region, token, now))
}

/// Resolves `name` (a full id, or a suffix of the operator's) to a probe the
/// operator may manage.
pub async fn owned(app: &App, op: &OperatorRow, name: &str) -> Result<ProbeRow, Error> {
    let name = name.trim();
    let full =
        if name.starts_with(&format!("{}-", op.slug)) { name.to_string() } else { format!("{}-{name}", op.slug) };
    let admin = app.cfg.admin_bgm_user_ids.contains(&op.bgm_user_id);
    for candidate in [name.to_string(), full] {
        if let Some(p) = app.store.probe_row(&candidate).await? {
            if p.operator_id == Some(op.id) || admin {
                return Ok(p);
            }
            return Err(Error::Forbidden("这个探针不属于你".into()));
        }
    }
    Err(Error::NotFound)
}

/// Revokes the probe's tokens and issues a new one. A retired probe comes
/// back on probation.
pub async fn rotate(app: &App, op: &OperatorRow, name: &str) -> Result<IssuedToken, Error> {
    let p = owned(app, op, name).await?;
    if in_legacy_namespace(app, &p.name) && p.operator_id != Some(op.id) {
        return Err(Error::Forbidden("旧版令牌管理的探针不能在这里轮换".into()));
    }
    let token = new_token();
    let now = now();
    app.store.rotate_token(&p.name, Some(op.id), &hash_token(&token), now).await?;
    if p.standing == "disabled" {
        app.store.set_probe_standing(&p.name, "probation").await?;
        app.monitor.set_standing(&p.name, Standing::Probation);
    }
    tracing::info!(probe = p.name, operator = op.slug, "probe token rotated");
    Ok(issued(app, &p.name, &p.region, token, now))
}

/// Revokes the probe's tokens and stops its votes; its history stays.
pub async fn retire(app: &App, op: &OperatorRow, name: &str) -> Result<String, Error> {
    let p = owned(app, op, name).await?;
    app.store.retire_probe(&p.name, now()).await?;
    app.monitor.set_standing(&p.name, Standing::Disabled);
    tracing::info!(probe = p.name, operator = op.slug, "probe retired");
    Ok(p.name)
}

fn credential_name(c: Credential) -> &'static str {
    match c {
        Credential::None => "none",
        Credential::Cookie => "cookie",
        Credential::Bearer => "bearer",
        Credential::BearerOrCookie => "bearer_or_cookie",
    }
}

pub fn to_console(app: &App, p: ProbeRow, now: i64) -> ConsoleProbe {
    let agreement = app.console.agreement(&p.name);
    let signed_in = app.monitor.signed_in(&p.name, now, ONLINE_WITHIN);
    let token_seen = app.console.token_seen(&p.name);
    ConsoleProbe {
        online: p.last_seen > 0 && now - p.last_seen < ONLINE_WITHIN,
        issues: app
            .monitor
            .probe_issues(&p.name)
            .into_iter()
            .map(|(component, reason, credential)| ProbeIssue {
                component,
                reason: reason.into(),
                credential: credential_name(credential).into(),
            })
            .collect(),
        agreement: agreement.map(|a| a.1),
        agreement_checks: agreement.map_or(0, |a| a.0),
        name: p.name,
        region: p.region,
        last_seen: p.last_seen,
        protocol: p.protocol.map(Into::into),
        version: p.version,
        standing: p.standing,
        operator: p.operator,
        pending_owner: p.pending_owner_bgm_id,
        has_token: p.has_token,
        signed_in,
        token_seen,
    }
}

/// Picks a slug for a new operator: their Bangumi username when it is free
/// and clashes with no existing probe namespace, else `u<id>`.
pub async fn assign_slug(app: &App, username: &str, bgm_id: i64) -> anyhow::Result<String> {
    const RESERVED: [&str; 8] = ["admin", "api", "bgm", "bangumi", "chii", "probe", "status", "test"];
    let mut cleaned = String::new();
    for c in username.to_ascii_lowercase().chars() {
        match c {
            'a'..='z' | '0'..='9' => cleaned.push(c),
            '-' | '_' | '.' if !cleaned.is_empty() && !cleaned.ends_with('-') => cleaned.push('-'),
            _ => {}
        }
    }
    let cleaned = cleaned.trim_end_matches('-').chars().take(24).collect::<String>();
    let mut candidates = vec![];
    if cleaned.len() >= 2 && !RESERVED.contains(&cleaned.as_str()) {
        candidates.push(cleaned);
    }
    candidates.push(format!("u{bgm_id}"));
    for c in candidates {
        let dashed = format!("{c}-");
        let legacy =
            app.cfg.token_prefixes.iter().any(|(_, p)| dashed.starts_with(p.as_str()) || p.starts_with(&dashed));
        if !legacy && !app.store.slug_taken(&c).await? {
            return Ok(c);
        }
    }
    Ok(format!("u{bgm_id}-{}", hex::encode(rand::random::<[u8; 2]>())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffixes() {
        assert!(valid_suffix("tokyo-1"));
        assert!(!valid_suffix("Tokyo"));
        assert!(!valid_suffix("-a") && !valid_suffix("a-") && !valid_suffix(""));
        assert!(!valid_suffix(&"a".repeat(33)));
        assert!(new_token().starts_with("bgsp_") && new_token().len() == 69);
    }

    #[test]
    fn auto_names() {
        let names: Vec<_> = auto_suffixes("jp").take(3).collect();
        assert_eq!(names, ["jp-1", "jp-2", "jp-3"]);
        assert!(auto_suffixes("jp").all(|s| valid_suffix(&s)));
        assert_eq!(auto_suffixes("jp").count(), AUTO_NAMES as usize);
    }
}
