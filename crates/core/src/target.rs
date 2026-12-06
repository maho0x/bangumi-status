//! The single registry of what Bangumi Status monitors: every `(domain, kind)`
//! component, how a probe checks it, how the response is classified, and how
//! the rest of the system treats it. Adding or retiring a target is an edit to
//! [`ALL`] and nothing else.

use std::fmt;

use bgs_proto::v2::{self, Credential};
use bgs_proto::{Kind, api};
use serde::{Deserialize, Serialize};

/// Probes in this region never vote: they see the GFW, not Bangumi.
pub const EXCLUDED_REGION: &str = "cn";

/// Bytes of a 2xx body a probe reads for signatures and captures.
pub const BODY_LIMIT: usize = 256 * 1024;

/// Identifies one monitored `(domain, kind)` pair.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ComponentKey {
    pub domain: String,
    pub kind: Kind,
}

impl ComponentKey {
    pub fn new(domain: impl Into<String>, kind: Kind) -> Self {
        Self { domain: domain.into(), kind }
    }
}

impl fmt::Display for ComponentKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}|{}", self.domain, self.kind.as_str())
    }
}

/// One monitored component.
#[derive(Clone, Copy, Debug)]
pub struct Target {
    pub domain: &'static str,
    pub kind: Kind,
    pub label: &'static str,

    // Probe side.
    pub url: &'static str,
    /// Send `Accept: application/json`; error-page signatures do not apply.
    pub json: bool,
    pub credential: Credential,
    /// A marker signature that must appear in a 2xx body, otherwise the
    /// session is not actually signed in.
    pub marker: Option<&'static str>,
    /// 401/403 mean the credential was refused.
    pub auth_errors: bool,
    /// 301/302 mean an expired session bounced to the login page.
    pub redirects: bool,
    /// Scrape the site-wide "online: N" badge from this response.
    pub online: bool,

    // Aggregator side.
    /// Announce transitions on Telegram and in the QQ group (OneBot).
    pub alert: bool,
}

/// The authoritative, UI-ordered list of monitored components.
pub static ALL: &[Target] = &[
    Target { domain: "bgm.tv", kind: Kind::Guest, label: "bgm.tv · Guest", url: "https://bgm.tv/", ..BASE },
    Target {
        domain: "bgm.tv",
        kind: Kind::Auth,
        label: "bgm.tv · Authenticated",
        url: "https://bgm.tv/",
        credential: Credential::Cookie,
        marker: Some(MARKER_LOGOUT),
        redirects: true,
        alert: true,
        ..BASE
    },
    Target {
        domain: "bangumi.tv", kind: Kind::Guest, label: "bangumi.tv · Guest", url: "https://bangumi.tv/", ..BASE
    },
    // The session cookie is scoped to .bangumi.tv, so only this response
    // carries the signed-in "online: N" badge.
    Target {
        domain: "bangumi.tv",
        kind: Kind::Auth,
        label: "bangumi.tv · Authenticated",
        url: "https://bangumi.tv/",
        credential: Credential::Cookie,
        marker: Some(MARKER_LOGOUT),
        redirects: true,
        online: true,
        alert: true,
        ..BASE
    },
    Target {
        domain: "next.bgm.tv/p1",
        kind: Kind::Guest,
        label: "next.bgm.tv · API (/p1)",
        url: "https://next.bgm.tv/p1/subjects/1",
        json: true,
        ..BASE
    },
    Target {
        domain: "next.bgm.tv/p1",
        kind: Kind::Auth,
        label: "next.bgm.tv · Authenticated (/p1/me)",
        url: "https://next.bgm.tv/p1/me",
        json: true,
        credential: Credential::BearerOrCookie,
        auth_errors: true,
        ..BASE
    },
    Target {
        domain: "api.bgm.tv",
        kind: Kind::Guest,
        label: "api.bgm.tv · Public endpoint",
        url: "https://api.bgm.tv/v0/subjects/1",
        json: true,
        auth_errors: true,
        ..BASE
    },
    Target {
        domain: "api.bgm.tv",
        kind: Kind::Auth,
        label: "api.bgm.tv · Authenticated",
        url: "https://api.bgm.tv/v0/me",
        json: true,
        credential: Credential::Bearer,
        auth_errors: true,
        ..BASE
    },
];

const BASE: Target = Target {
    domain: "",
    kind: Kind::Guest,
    label: "",
    url: "",
    json: false,
    credential: Credential::None,
    marker: None,
    auth_errors: false,
    redirects: false,
    online: false,
    alert: false,
};

impl Target {
    pub fn key(&self) -> ComponentKey {
        ComponentKey::new(self.domain, self.kind)
    }

    pub fn component(&self) -> api::Component {
        api::Component { domain: self.domain.into(), kind: self.kind, label: self.label.into() }
    }
}

/// Every monitored component in UI order.
pub fn components() -> Vec<api::Component> {
    ALL.iter().map(Target::component).collect()
}

pub fn lookup(domain: &str, kind: Kind) -> Option<&'static Target> {
    ALL.iter().find(|t| t.domain == domain && t.kind == kind)
}

/// Whether results for `(domain, kind)` are still accepted.
pub fn monitored(domain: &str, kind: Kind) -> bool {
    lookup(domain, kind).is_some()
}

/// Position in [`ALL`], the page's order; unknown components sort last.
pub fn position(domain: &str, kind: Kind) -> usize {
    ALL.iter().position(|t| t.domain == domain && t.kind == kind).unwrap_or(usize::MAX)
}

/// Whether transitions of `(domain, kind)` are announced in chats.
pub fn alertable(domain: &str, kind: Kind) -> bool {
    lookup(domain, kind).is_some_and(|t| t.alert)
}

/// Names a component, including decommissioned ones that only survive in the
/// incident archive.
pub fn label(domain: &str, kind: Kind) -> String {
    match lookup(domain, kind) {
        Some(t) => t.label.into(),
        None => match kind {
            Kind::Guest => format!("{domain} · Guest"),
            Kind::Auth => format!("{domain} · Authenticated"),
        },
    }
}

// --- Body signatures -------------------------------------------------------

/// Proves a page was rendered for a signed-in session.
pub const MARKER_LOGOUT: &str = "logout";
/// Bangumi's error template, served with HTTP 200 when the database is gone.
pub const SIG_CHOBITS_MYSQL: &str = "chobits_mysql";

/// Which bodies an error signature is tested against.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Applies {
    Html,
    Json,
    All,
}

impl Applies {
    pub fn to(self, t: &Target) -> bool {
        match self {
            Applies::Html => !t.json,
            Applies::Json => t.json,
            Applies::All => true,
        }
    }
}

/// A body pattern that, when present in a 2xx response, means the origin
/// itself reported a failure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorSignature {
    pub signature: v2::Signature,
    pub applies: Applies,
}

/// The signature catalog: the built-in markers plus error signatures, which
/// admins can extend at runtime without redeploying probes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Catalog {
    pub errors: Vec<ErrorSignature>,
}

impl Default for Catalog {
    fn default() -> Self {
        Self {
            errors: vec![ErrorSignature {
                signature: v2::Signature {
                    name: SIG_CHOBITS_MYSQL.into(),
                    all: vec!["chobits said".into(), "can not connect to mysql server".into()],
                },
                applies: Applies::Html,
            }],
        }
    }
}

impl Catalog {
    fn markers() -> Vec<v2::Signature> {
        vec![v2::Signature { name: MARKER_LOGOUT.into(), all: vec!["logout".into()] }]
    }

    /// Error signatures that apply to `t`.
    pub fn errors_for<'a>(&'a self, t: &'a Target) -> impl Iterator<Item = &'a ErrorSignature> + 'a {
        self.errors.iter().filter(|e| e.applies.to(t))
    }

    pub fn is_error(&self, name: &str) -> bool {
        self.errors.iter().any(|e| e.signature.name == name)
    }

    /// Builds the plan's target list and signature table.
    pub fn plan_targets(&self, timeout_ms: u32) -> (Vec<v2::PlanTarget>, Vec<v2::Signature>, Vec<v2::Capture>) {
        let targets = ALL
            .iter()
            .map(|t| {
                let mut signatures: Vec<String> = t.marker.iter().map(|m| (*m).to_string()).collect();
                signatures.extend(self.errors_for(t).map(|e| e.signature.name.clone()));
                v2::PlanTarget {
                    domain: t.domain.into(),
                    kind: t.kind,
                    url: t.url.into(),
                    credential: t.credential,
                    accept_json: t.json,
                    timeout_ms,
                    signatures,
                    captures: if t.online { vec![CAPTURE_ONLINE.into()] } else { vec![] },
                }
            })
            .collect();
        let mut signatures = Self::markers();
        signatures.extend(self.errors.iter().map(|e| e.signature.clone()));
        let captures = vec![v2::Capture { name: CAPTURE_ONLINE.into(), regex: r"online:\s*(\d+)".into() }];
        (targets, signatures, captures)
    }
}

/// The site-wide "online: N" badge.
pub const CAPTURE_ONLINE: &str = "online";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_unique_and_alertable_matches_go() {
        let mut keys: Vec<_> = ALL.iter().map(Target::key).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), ALL.len());
        let alerting: Vec<_> = ALL.iter().filter(|t| t.alert).map(|t| t.key().to_string()).collect();
        assert_eq!(alerting, ["bgm.tv|auth", "bangumi.tv|auth"]);
    }

    #[test]
    fn chobits_signature_only_applies_to_html() {
        let (targets, sigs, _) = Catalog::default().plan_targets(15_000);
        let auth = targets.iter().find(|t| t.domain == "bgm.tv" && t.kind == Kind::Auth).unwrap();
        assert_eq!(auth.signatures, ["logout", "chobits_mysql"]);
        let api = targets.iter().find(|t| t.domain == "api.bgm.tv").unwrap();
        assert!(api.signatures.is_empty());
        assert!(sigs.iter().any(|s| s.name == "chobits_mysql"));
        let body = "<h2>Chobits Said:</h2>Can not connect to MySQL server<br>".to_lowercase();
        assert!(sigs.iter().find(|s| s.name == "chobits_mysql").unwrap().matches(&body));
    }
}
