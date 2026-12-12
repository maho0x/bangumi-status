//! Self-service for probe operators: sign in with Bangumi, manage probes and
//! their tokens, link a Telegram chat; admins also curate standings, error
//! signatures and see the notification log.
//!
//! Sessions are an HttpOnly, SameSite=Lax cookie whose SHA-256 is stored.
//! Every state-changing request must carry an `Origin` matching its `Host`,
//! which together with SameSite keeps other sites from acting for a user.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bgs_core::target::{Applies, Catalog, ErrorSignature};
use bgs_proto::v2;

use crate::auth::hash_token;
use crate::config::Config;
use crate::http::App;
use crate::now;
use crate::store::{OperatorRow, Store};

mod api;
pub mod bot;
pub mod jobs;
pub mod oauth;
pub mod probes;
pub mod seal;

pub use api::sign_in;

const SESSION_COOKIE: &str = "bgs_session";
const STATE_COOKIE: &str = "bgs_oauth_state";
const SESSION_TTL: i64 = 30 * 86_400;

pub struct Console {
    pub oauth: Option<oauth::OAuth>,
    pub sealer: Option<seal::Sealer>,
    /// Per probe: `(checks, share agreeing)` over the last day.
    agreement: RwLock<HashMap<String, (i64, f64)>>,
    /// Per probe: when it last reported with its own console token.
    token_seen: RwLock<HashMap<String, i64>>,
    /// Set once the Telegram bot is polling.
    pub bot_username: OnceLock<String>,
    secure_cookies: bool,
}

impl Console {
    pub fn new(cfg: &Config) -> Self {
        let oauth = match (&cfg.oauth_client_id, &cfg.oauth_client_secret) {
            (Some(id), Some(secret)) => Some(oauth::OAuth::new(
                crate::net::http_client(&cfg.bangumi_user_agent, false).expect("http client"),
                id.clone(),
                secret.clone(),
                &cfg.public_url,
            )),
            _ => None,
        };
        Self {
            oauth,
            sealer: cfg.app_secret_key.as_ref().map(seal::Sealer::new),
            agreement: RwLock::default(),
            token_seen: RwLock::default(),
            bot_username: OnceLock::new(),
            secure_cookies: cfg.public_url.starts_with("https://"),
        }
    }

    pub fn agreement(&self, probe: &str) -> Option<(i64, f64)> {
        self.agreement.read().expect("agreement lock").get(probe).copied()
    }

    pub fn saw_token(&self, probe: &str, now: i64) {
        self.token_seen.write().expect("token_seen lock").insert(probe.to_string(), now);
    }

    pub fn token_seen(&self, probe: &str) -> i64 {
        self.token_seen.read().expect("token_seen lock").get(probe).copied().unwrap_or(0)
    }

    pub fn set_agreement(&self, m: HashMap<String, (i64, f64)>) {
        *self.agreement.write().expect("agreement lock") = m;
    }

    fn cookie(&self, name: &str, value: &str, path: &str, max_age: i64) -> String {
        let secure = if self.secure_cookies { "; Secure" } else { "" };
        format!("{name}={value}; Path={path}; Max-Age={max_age}; HttpOnly; SameSite=Lax{secure}")
    }

    /// The OAuth access token a probe may use, when its operator opted in.
    pub async fn bearer_for(&self, store: &Store, probe: &str) -> Option<String> {
        let sealer = self.sealer.as_ref()?;
        let t = store.probe_oauth(probe).await.ok().flatten()?;
        if t.expires_at <= now() + 600 {
            return None;
        }
        sealer.open(&t.access).ok()
    }
}

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/auth/bangumi/login", get(api::login))
        .route("/auth/bangumi/callback", get(api::callback))
        .route("/auth/logout", post(api::logout))
        .route("/api/console/me", get(api::me))
        .route("/api/console/settings", post(api::settings))
        .route("/api/console/probes", get(api::probes).post(api::create_probe))
        .route("/api/console/probes/{name}/rotate", post(api::rotate))
        .route("/api/console/probes/{name}", axum::routing::delete(api::remove))
        .route("/api/console/telegram/link", post(api::link_telegram))
        .route("/api/console/telegram/unlink", post(api::unlink_telegram))
        .route("/api/console/admin/probes", get(api::admin_probes))
        .route("/api/console/admin/probes/{name}", post(api::admin_update_probe))
        .route("/api/console/admin/operators", get(api::admin_operators))
        .route("/api/console/admin/operators/{id}", post(api::admin_update_operator))
        .route("/api/console/admin/signatures", get(api::admin_signatures).post(api::admin_put_signature))
        .route("/api/console/admin/signatures/{name}", axum::routing::delete(api::admin_delete_signature))
        .route("/api/console/admin/outbox", get(api::admin_outbox))
}

/// A signed-in operator.
pub struct Session {
    pub op: OperatorRow,
    pub admin: bool,
    token_hash: String,
}

/// A signed-in admin.
pub struct Admin(pub Session);

fn error(status: StatusCode, msg: &str) -> Response {
    (status, Json(serde_json::json!({ "error": msg }))).into_response()
}

pub fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

/// A state-changing request must come from a page of this site.
pub fn same_origin(headers: &HeaderMap) -> bool {
    let h = |n: &str| headers.get(n).and_then(|v| v.to_str().ok());
    let Some(origin) = h("origin") else { return false };
    // `Host` only: the proxy sets it, while it passes a client's
    // X-Forwarded-Host through untouched.
    let Some(host) = h("host") else { return false };
    origin.split_once("://").is_some_and(|(_, o)| o.eq_ignore_ascii_case(host.trim()))
}

impl FromRequestParts<Arc<App>> for Session {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, Self::Rejection> {
        if !matches!(parts.method, Method::GET | Method::HEAD) && !same_origin(&parts.headers) {
            return Err(error(StatusCode::FORBIDDEN, "cross-origin request refused"));
        }
        let Some(token) = cookie_value(&parts.headers, SESSION_COOKIE) else {
            return Err(error(StatusCode::UNAUTHORIZED, "not signed in"));
        };
        let token_hash = hash_token(token);
        match app.store.session_operator(&token_hash, now()).await {
            Ok(Some(op)) => {
                let admin = app.cfg.admin_bgm_user_ids.contains(&op.bgm_user_id);
                Ok(Session { op, admin, token_hash })
            }
            Ok(None) => Err(error(StatusCode::UNAUTHORIZED, "not signed in")),
            Err(err) => {
                tracing::error!(%err, "session lookup");
                Err(error(StatusCode::INTERNAL_SERVER_ERROR, "internal error"))
            }
        }
    }
}

impl FromRequestParts<Arc<App>> for Admin {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, Self::Rejection> {
        let s = Session::from_request_parts(parts, app).await?;
        if !s.admin {
            return Err(error(StatusCode::FORBIDDEN, "admins only"));
        }
        Ok(Admin(s))
    }
}

/// Rebuilds the catalog from the built-ins plus admin-added signatures.
pub async fn reload_catalog(app: &App) -> anyhow::Result<()> {
    let mut catalog = Catalog::default();
    for s in app.store.signatures().await? {
        let Some(applies) = parse_applies(&s.applies) else { continue };
        if catalog.errors.iter().any(|e| e.signature.name == s.name) {
            continue;
        }
        catalog.errors.push(ErrorSignature { signature: v2::Signature { name: s.name, all: s.all_of }, applies });
    }
    let n = catalog.errors.len();
    *app.catalog.write().expect("catalog lock") = catalog;
    tracing::info!(signatures = n, "error signature catalog loaded");
    Ok(())
}

pub fn parse_applies(s: &str) -> Option<Applies> {
    match s {
        "html" => Some(Applies::Html),
        "json" => Some(Applies::Json),
        "all" => Some(Applies::All),
        _ => None,
    }
}

pub fn applies_str(a: Applies) -> &'static str {
    match a {
        Applies::Html => "html",
        Applies::Json => "json",
        Applies::All => "all",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_and_cookies() {
        let mut h = HeaderMap::new();
        h.insert("host", "bgm-status.ry.mk".parse().unwrap());
        assert!(!same_origin(&h));
        h.insert("origin", "https://bgm-status.ry.mk".parse().unwrap());
        assert!(same_origin(&h));
        h.insert("origin", "https://evil.example".parse().unwrap());
        assert!(!same_origin(&h));
        h.insert("x-forwarded-host", "evil.example".parse().unwrap());
        assert!(!same_origin(&h), "X-Forwarded-Host is client-controlled");

        let mut h = HeaderMap::new();
        h.insert("cookie", "a=1; bgs_session=xyz; b=2".parse().unwrap());
        assert_eq!(cookie_value(&h, "bgs_session"), Some("xyz"));
        assert_eq!(cookie_value(&h, "nope"), None);
    }
}
