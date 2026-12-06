//! `/auth/*` and `/api/console/*` handlers.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bgs_core::engine::Standing;
use bgs_core::target::Catalog;
use bgs_proto::console::{LinkCode, Me, NewProbe, Operator, OutboxEntry, ProbeUpdate, Settings, SignatureEntry};
use serde::Deserialize;

use super::probes::{self, Error};
use super::{Admin, SESSION_COOKIE, SESSION_TTL, STATE_COOKIE, Session, applies_str, cookie_value, error};
use crate::auth::hash_token;
use crate::http::App;
use crate::now;
use crate::store::{SealedTokens, SignatureRow};

fn reply(e: Error) -> Response {
    match e {
        Error::Invalid(m) => error(StatusCode::BAD_REQUEST, &m),
        Error::Forbidden(m) => error(StatusCode::FORBIDDEN, &m),
        Error::NotFound => error(StatusCode::NOT_FOUND, "no such probe"),
        Error::Internal(err) => {
            tracing::error!(err = format!("{err:#}"), "console");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

fn internal(err: anyhow::Error) -> Response {
    reply(Error::Internal(err))
}

/// A small HTML page for the browser-facing OAuth endpoints.
fn page(status: StatusCode, msg: &str) -> Response {
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>Bangumi Status</title><p>{}</p><p><a href=\"/console\">返回控制台</a></p>",
        bgs_core::notify::format::html_escape(msg)
    );
    (status, [(header::CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response()
}

// --- Sign-in -------------------------------------------------------------------

pub async fn login(State(app): State<Arc<App>>) -> Response {
    let Some(oauth) = &app.console.oauth else {
        return page(StatusCode::NOT_FOUND, "控制台未启用（未配置 BGM_OAUTH_CLIENT_ID / BGM_OAUTH_CLIENT_SECRET）。");
    };
    let state = hex::encode(rand::random::<[u8; 16]>());
    let cookie = app.console.cookie(STATE_COOKIE, &state, "/auth/bangumi", 600);
    (StatusCode::FOUND, [(header::LOCATION, oauth.authorize_url(&state)), (header::SET_COOKIE, cookie)]).into_response()
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
}

pub async fn callback(State(app): State<Arc<App>>, headers: HeaderMap, Query(q): Query<CallbackQuery>) -> Response {
    let Some(oauth) = &app.console.oauth else { return page(StatusCode::NOT_FOUND, "控制台未启用。") };
    let expected = cookie_value(&headers, STATE_COOKIE).unwrap_or_default();
    let (Some(code), Some(state)) = (q.code.as_deref(), q.state.as_deref()) else {
        return page(StatusCode::BAD_REQUEST, "登录被取消或缺少参数。");
    };
    if expected.is_empty() || expected != state {
        return page(StatusCode::BAD_REQUEST, "登录状态已过期，请重新登录。");
    }
    let tokens = match oauth.exchange(code).await {
        Ok(t) => t,
        Err(err) => {
            tracing::warn!(err = format!("{err:#}"), "oauth exchange");
            return page(StatusCode::BAD_GATEWAY, "无法向 Bangumi 换取授权，请稍后重试。");
        }
    };
    let user = match oauth.me(&tokens.access_token).await {
        Ok(u) => u,
        Err(err) => {
            tracing::warn!(err = format!("{err:#}"), "oauth /v0/me");
            return page(StatusCode::BAD_GATEWAY, "无法读取 Bangumi 用户信息，请稍后重试。");
        }
    };
    let now = now();
    let op = match sign_in(&app, &user, now).await {
        Ok(op) => op,
        Err(err) => return internal(err),
    };
    if op.status != "active" {
        return page(StatusCode::FORBIDDEN, "这个运营者账号已被停用。");
    }
    if let Some(sealer) = &app.console.sealer {
        let sealed = sealer.seal(&tokens.access_token).and_then(|access| {
            Ok(SealedTokens {
                operator_id: op.id,
                access,
                refresh: sealer.seal(&tokens.refresh_token)?,
                expires_at: now + tokens.expires_in,
            })
        });
        match sealed {
            Ok(t) => {
                if let Err(err) = app.store.save_oauth(&t, now).await {
                    tracing::warn!(%err, "save oauth tokens");
                }
            }
            Err(err) => tracing::warn!(%err, "seal oauth tokens"),
        }
    }
    let token = hex::encode(rand::random::<[u8; 32]>());
    if let Err(err) = app.store.create_session(&hash_token(&token), op.id, now, now + SESSION_TTL).await {
        return internal(err);
    }
    tracing::info!(operator = op.slug, bgm_user = op.bgm_user_id, "operator signed in");
    let mut res = (StatusCode::SEE_OTHER, [(header::LOCATION, "/console")]).into_response();
    let h = res.headers_mut();
    h.append(header::SET_COOKIE, app.console.cookie(SESSION_COOKIE, &token, "/", SESSION_TTL).parse().expect("cookie"));
    h.append(header::SET_COOKIE, app.console.cookie(STATE_COOKIE, "", "/auth/bangumi", 0).parse().expect("cookie"));
    res
}

/// The operator behind a Bangumi sign-in, registered on first sight. Probes
/// an admin promised to this Bangumi user become theirs here.
pub async fn sign_in(app: &App, user: &super::oauth::User, now: i64) -> anyhow::Result<crate::store::OperatorRow> {
    let op = match app.store.operator_by_bgm(user.id).await? {
        Some(op) => {
            app.store.touch_operator(op.id, &user.username, &user.nickname, now).await?;
            op
        }
        None => {
            let slug = probes::assign_slug(app, &user.username, user.id).await?;
            // New operators hand their OAuth token to their own probes by
            // default, so none of them needs a BGM_API_TOKEN. It only works
            // when tokens can be sealed; the console can turn it off.
            let share = app.console.sealer.is_some();
            let op = app.store.insert_operator(user.id, &user.username, &user.nickname, &slug, share, now).await?;
            tracing::info!(operator = slug, bgm_user = user.id, "operator registered");
            op
        }
    };
    let claimed = app.store.claim_pending_probes(op.id, user.id).await?;
    if !claimed.is_empty() {
        tracing::info!(operator = op.slug, probes = claimed.join(","), "pre-assigned probes claimed");
    }
    Ok(op)
}

pub async fn logout(State(app): State<Arc<App>>, s: Session) -> Response {
    if let Err(err) = app.store.delete_session(&s.token_hash).await {
        return internal(err);
    }
    let mut res = StatusCode::NO_CONTENT.into_response();
    res.headers_mut()
        .insert(header::SET_COOKIE, app.console.cookie(SESSION_COOKIE, "", "/", 0).parse().expect("cookie"));
    res
}

// --- Operator ------------------------------------------------------------------

pub async fn me(State(app): State<Arc<App>>, s: Session) -> Response {
    let oauth_stored = match app.store.oauth(s.op.id).await {
        Ok(t) => app.console.sealer.is_some() && t.is_some_and(|t| t.expires_at > now()),
        Err(err) => return internal(err),
    };
    Json(Me {
        operator: Operator {
            id: s.op.id,
            bgm_user_id: s.op.bgm_user_id,
            slug: s.op.slug,
            username: s.op.username,
            nickname: s.op.nickname,
            status: s.op.status,
            admin: s.admin,
            telegram_linked: s.op.telegram_chat_id.is_some(),
            muted: s.op.muted,
            share_oauth: s.op.share_oauth,
        },
        oauth_stored,
        bot_username: app.console.bot_username.get().cloned(),
        max_probes: app.cfg.max_probes_per_operator,
        agg_url: app.cfg.public_url.clone(),
    })
    .into_response()
}

pub async fn settings(State(app): State<Arc<App>>, s: Session, Json(b): Json<Settings>) -> Response {
    if b.share_oauth == Some(true) {
        let stored = app.store.oauth(s.op.id).await.ok().flatten().is_some_and(|t| t.expires_at > now());
        if !stored || app.console.sealer.is_none() {
            return error(StatusCode::BAD_REQUEST, "服务器没有可用的 OAuth 令牌，请重新登录后再试");
        }
    }
    match app.store.update_operator_settings(s.op.id, b.muted, b.share_oauth).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => internal(err),
    }
}

pub async fn probes(State(app): State<Arc<App>>, s: Session) -> Response {
    match app.store.console_probes(Some(s.op.id)).await {
        Ok(rows) => {
            let now = now();
            Json(rows.into_iter().map(|p| probes::to_console(&app, p, now)).collect::<Vec<_>>()).into_response()
        }
        Err(err) => internal(err),
    }
}

pub async fn create_probe(State(app): State<Arc<App>>, s: Session, Json(b): Json<NewProbe>) -> Response {
    match probes::create(&app, &s.op, &b.suffix, &b.region).await {
        Ok(t) => (StatusCode::CREATED, Json(t)).into_response(),
        Err(e) => reply(e),
    }
}

pub async fn rotate(State(app): State<Arc<App>>, s: Session, Path(name): Path<String>) -> Response {
    match probes::rotate(&app, &s.op, &name).await {
        Ok(t) => Json(t).into_response(),
        Err(e) => reply(e),
    }
}

pub async fn remove(State(app): State<Arc<App>>, s: Session, Path(name): Path<String>) -> Response {
    match probes::retire(&app, &s.op, &name).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => reply(e),
    }
}

/// Link codes live ten minutes.
const LINK_TTL: i64 = 600;

pub async fn link_telegram(State(app): State<Arc<App>>, s: Session) -> Response {
    let Some(bot) = app.console.bot_username.get() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "Telegram 机器人未运行");
    };
    // Unambiguous characters only: the code may be typed by hand.
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let code: String =
        rand::random::<[u8; 10]>().iter().map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char).collect();
    let expires_at = now() + LINK_TTL;
    if let Err(err) = app.store.create_link_code(&hash_token(&code), s.op.id, expires_at).await {
        return internal(err);
    }
    Json(LinkCode { link: Some(format!("https://t.me/{bot}?start={code}")), code, expires_at }).into_response()
}

pub async fn unlink_telegram(State(app): State<Arc<App>>, s: Session) -> Response {
    let Some(chat) = s.op.telegram_chat_id else { return StatusCode::NO_CONTENT.into_response() };
    match app.store.unlink_telegram(&chat).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => internal(err),
    }
}

// --- Admin -----------------------------------------------------------------------

pub async fn admin_probes(State(app): State<Arc<App>>, _: Admin) -> Response {
    match app.store.console_probes(None).await {
        Ok(rows) => {
            let now = now();
            Json(rows.into_iter().map(|p| probes::to_console(&app, p, now)).collect::<Vec<_>>()).into_response()
        }
        Err(err) => internal(err),
    }
}

pub async fn admin_update_probe(
    State(app): State<Arc<App>>,
    Admin(s): Admin,
    Path(name): Path<String>,
    Json(b): Json<ProbeUpdate>,
) -> Response {
    let r = async {
        if app.store.probe_row(&name).await?.is_none() {
            return Ok(Some(error(StatusCode::NOT_FOUND, "no such probe")));
        }
        if let Some(st) = b.standing.as_deref() {
            let standing = match st {
                "active" => Standing::Active,
                "probation" => Standing::Probation,
                "disabled" => Standing::Disabled,
                _ => return Ok(Some(error(StatusCode::BAD_REQUEST, "standing must be active, probation or disabled"))),
            };
            app.store.set_probe_standing(&name, st).await?;
            app.monitor.set_standing(&name, standing);
            tracing::info!(probe = name, standing = st, by = s.op.slug, "probe standing changed");
        }
        if let Some(who) = b.operator.as_deref().map(str::trim) {
            // Owners are named by Bangumi user id: the one identity every
            // operator has, unlike slugs, which are only probe-name prefixes.
            // Someone who has not signed in yet gets the probe when they do.
            if who.is_empty() {
                app.store.set_probe_operator(&name, None).await?;
                tracing::info!(probe = name, by = s.op.slug, "probe released");
            } else {
                let Some(bgm_id) = who.parse::<i64>().ok().filter(|id| *id > 0) else {
                    return Ok(Some(error(StatusCode::BAD_REQUEST, "请填运营者的 Bangumi 数字 ID")));
                };
                match app.store.operator_by_bgm(bgm_id).await? {
                    Some(op) => {
                        app.store.set_probe_operator(&name, Some(op.id)).await?;
                        tracing::info!(probe = name, operator = op.slug, by = s.op.slug, "probe operator changed");
                    }
                    None => {
                        app.store.set_probe_pending_owner(&name, bgm_id).await?;
                        tracing::info!(
                            probe = name,
                            bgm_user = bgm_id,
                            by = s.op.slug,
                            "probe promised to a future operator"
                        );
                    }
                }
            }
        }
        anyhow::Ok(None)
    };
    match r.await {
        Ok(Some(res)) => res,
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => internal(err),
    }
}

pub async fn admin_operators(State(app): State<Arc<App>>, _: Admin) -> Response {
    match app.store.list_operators().await {
        Ok(v) => Json(v).into_response(),
        Err(err) => internal(err),
    }
}

#[derive(Deserialize)]
pub struct OperatorUpdate {
    status: String,
}

pub async fn admin_update_operator(
    State(app): State<Arc<App>>,
    Admin(s): Admin,
    Path(id): Path<i64>,
    Json(b): Json<OperatorUpdate>,
) -> Response {
    if !matches!(b.status.as_str(), "active" | "disabled") {
        return error(StatusCode::BAD_REQUEST, "status must be active or disabled");
    }
    let r = async {
        app.store.set_operator_status(id, &b.status).await?;
        if b.status == "disabled" {
            // A disabled operator's probes stop reporting and voting.
            for p in app.store.console_probes(Some(id)).await? {
                app.store.retire_probe(&p.name, now()).await?;
                app.monitor.set_standing(&p.name, Standing::Disabled);
            }
        }
        anyhow::Ok(())
    };
    match r.await {
        Ok(()) => {
            tracing::info!(operator = id, status = b.status, by = s.op.slug, "operator status changed");
            StatusCode::NO_CONTENT.into_response()
        }
        Err(err) => internal(err),
    }
}

pub async fn admin_signatures(State(app): State<Arc<App>>, _: Admin) -> Response {
    let builtin = Catalog::default();
    let catalog = app.catalog.read().expect("catalog lock").clone();
    let list: Vec<SignatureEntry> = catalog
        .errors
        .iter()
        .map(|e| SignatureEntry {
            name: e.signature.name.clone(),
            applies: applies_str(e.applies).into(),
            all: e.signature.all.clone(),
            builtin: builtin.is_error(&e.signature.name),
        })
        .collect();
    Json(list).into_response()
}

/// Validates an admin-submitted signature.
pub fn check_signature(b: &SignatureEntry) -> Result<SignatureRow, &'static str> {
    let name = b.name.trim();
    if !(2..=40).contains(&name.len())
        || !name.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
    {
        return Err("name: 2–40 characters of a-z, 0-9 and _");
    }
    if name == bgs_core::target::MARKER_LOGOUT || Catalog::default().is_error(name) {
        return Err("built-in signatures cannot be replaced");
    }
    if super::parse_applies(&b.applies).is_none() {
        return Err("applies must be html, json or all");
    }
    let all: Vec<String> = b.all.iter().map(|n| n.trim().to_lowercase()).filter(|n| !n.is_empty()).collect();
    if all.is_empty() || all.len() > 5 || all.iter().any(|n| !(3..=200).contains(&n.chars().count())) {
        return Err("all: 1–5 phrases of 3–200 characters");
    }
    Ok(SignatureRow { name: name.into(), applies: b.applies.clone(), all_of: all })
}

pub async fn admin_put_signature(
    State(app): State<Arc<App>>,
    Admin(s): Admin,
    Json(b): Json<SignatureEntry>,
) -> Response {
    let row = match check_signature(&b) {
        Ok(r) => r,
        Err(msg) => return error(StatusCode::BAD_REQUEST, msg),
    };
    if let Err(err) = app.store.upsert_signature(&row, s.op.id, now()).await {
        return internal(err);
    }
    if let Err(err) = super::reload_catalog(&app).await {
        return internal(err);
    }
    tracing::info!(signature = row.name, by = s.op.slug, "error signature saved");
    StatusCode::NO_CONTENT.into_response()
}

pub async fn admin_delete_signature(
    State(app): State<Arc<App>>,
    Admin(s): Admin,
    Path(name): Path<String>,
) -> Response {
    match app.store.delete_signature(&name).await {
        Ok(false) => error(StatusCode::NOT_FOUND, "no such signature"),
        Ok(true) => {
            if let Err(err) = super::reload_catalog(&app).await {
                return internal(err);
            }
            tracing::info!(signature = name, by = s.op.slug, "error signature removed");
            StatusCode::NO_CONTENT.into_response()
        }
        Err(err) => internal(err),
    }
}

pub async fn admin_outbox(State(app): State<Arc<App>>, _: Admin) -> Response {
    match app.store.recent_outbox(200).await {
        Ok(rows) => Json(
            rows.into_iter()
                .map(|r| OutboxEntry {
                    id: r.id,
                    channel: r.channel,
                    op: r.op,
                    state: r.state,
                    text: r.text,
                    created_at: r.created_at,
                    sent_at: r.sent_at,
                    error: r.error,
                    attempts: r.attempts,
                })
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(err) => internal(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_are_validated() {
        let e = |name: &str, applies: &str, all: &[&str]| SignatureEntry {
            name: name.into(),
            applies: applies.into(),
            all: all.iter().map(|s| s.to_string()).collect(),
            builtin: false,
        };
        let ok = check_signature(&e("cf_502", "html", &["  Bad Gateway ", "cloudflare"])).unwrap();
        assert_eq!(ok.all_of, ["bad gateway", "cloudflare"]);
        assert!(check_signature(&e("chobits_mysql", "html", &["xxx"])).is_err(), "built-in");
        assert!(check_signature(&e("logout", "html", &["xxx"])).is_err(), "marker");
        assert!(check_signature(&e("Bad-Name", "html", &["xxx"])).is_err());
        assert!(check_signature(&e("x_y", "xml", &["xxx"])).is_err());
        assert!(check_signature(&e("x_y", "all", &[])).is_err());
        assert!(check_signature(&e("x_y", "all", &["ab"])).is_err());
    }
}
