//! The operator console's JSON API (`/api/console/*`).

use serde::{Deserialize, Serialize};

/// The signed-in operator.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Operator {
    pub id: i64,
    pub bgm_user_id: i64,
    pub slug: String,
    pub username: String,
    pub nickname: String,
    /// `active` or `disabled`.
    pub status: String,
    pub admin: bool,
    pub telegram_linked: bool,
    pub muted: bool,
    pub share_oauth: bool,
}

/// `GET /api/console/me`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Me {
    pub operator: Operator,
    /// The server holds a usable OAuth token for this operator, so
    /// `share_oauth` can take effect.
    pub oauth_stored: bool,
    /// The Telegram bot to link, when one is running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub bot_username: Option<String>,
    pub max_probes: i64,
    /// Where probes report to.
    pub agg_url: String,
}

/// A component on which a probe's votes are set aside, and why.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ProbeIssue {
    pub component: String,
    /// `credential`: its credential is refused while other probes succeed.
    pub reason: String,
    /// The credential the component is checked with: `cookie`, `bearer`
    /// (the API token or the shared OAuth grant) or `bearer_or_cookie`.
    #[serde(default)]
    pub credential: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ConsoleProbe {
    pub name: String,
    pub region: String,
    /// Unix seconds; 0 before the first report.
    pub last_seen: i64,
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub protocol: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub version: Option<String>,
    /// `active`, `probation` or `disabled`.
    pub standing: String,
    /// Owner's slug; absent for legacy probes nobody claimed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub operator: Option<String>,
    /// Bangumi user id the probe goes to when they first sign in (admins only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub pending_owner: Option<i64>,
    /// Share of the last day's checks that agreed with the other probes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub agreement: Option<f64>,
    pub agreement_checks: i64,
    pub issues: Vec<ProbeIssue>,
    /// The probe holds a console-issued token.
    pub has_token: bool,
    /// The probe is running the main sites' signed-in checks (it has a
    /// cookie): it voted on one of them within the last few minutes. Without
    /// one it checks public pages only, and those signed-in components, the
    /// ones that alert, never hear from it.
    #[serde(default)]
    pub signed_in: bool,
    /// Unix seconds of the last report made with the probe's own console
    /// token; 0 if none since the aggregator started. A legacy shared secret
    /// still works for any probe, so `last_seen` alone cannot tell whether a
    /// reissued token is in use yet.
    #[serde(default)]
    pub token_seen: i64,
}

/// `POST /api/console/probes`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct NewProbe {
    /// Becomes `<slug>-<suffix>`. Empty picks the first free `<region>-<n>`.
    #[serde(default)]
    pub suffix: String,
    /// ISO 3166-1 alpha-2.
    pub region: String,
}

/// A freshly issued probe token. Shown once; only its hash is kept.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct IssuedToken {
    pub probe: String,
    pub region: String,
    pub token: String,
    /// The one-line installer (systemd, Linux amd64/arm64), run as root.
    pub install: String,
    /// `KEY=value` lines for the probe's environment file.
    pub env: String,
    pub docker: String,
    /// Server time of issue: the probe is live once `last_seen` reaches it.
    pub issued_at: i64,
}

/// `POST /api/console/settings`; absent fields stay as they are.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Settings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub muted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub share_oauth: Option<bool>,
}

/// A one-time code for `/start <code>` in the Telegram bot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct LinkCode {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub link: Option<String>,
    pub expires_at: i64,
}

/// An error-page signature as admins see and edit it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SignatureEntry {
    pub name: String,
    /// `html`, `json` or `all`.
    pub applies: String,
    /// Case-insensitive substrings that must all appear.
    pub all: Vec<String>,
    /// Built in; cannot be removed.
    pub builtin: bool,
}

/// `POST /api/console/admin/probes/{name}`; absent fields stay as they are.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ProbeUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub standing: Option<String>,
    /// Hand a probe to an operator, named by their Bangumi user id (someone
    /// who has not signed in yet gets it when they do); empty releases it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub operator: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct OperatorEntry {
    pub id: i64,
    pub bgm_user_id: i64,
    pub slug: String,
    pub nickname: String,
    pub status: String,
    pub probes: i64,
    pub telegram_linked: bool,
    pub created_at: i64,
}

/// One outbox row, for the admin's delivery log.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct OutboxEntry {
    pub id: i64,
    pub channel: String,
    pub op: String,
    pub state: String,
    pub text: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub sent_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub error: Option<String>,
    pub attempts: i32,
}
