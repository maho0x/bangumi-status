use serde::{Deserialize, Serialize};

/// A rolled-up or per-probe status. Ordering for display is
/// `ok < none < degraded < down`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum Status {
    #[default]
    Ok,
    /// Insufficient recent, conclusive probe evidence.
    None,
    Degraded,
    Down,
}

impl Status {
    pub fn rank(self) -> u8 {
        match self {
            Status::Ok => 0,
            Status::None => 1,
            Status::Degraded => 2,
            Status::Down => 3,
        }
    }

    /// The more severe of `self` and `other`.
    #[must_use]
    pub fn worst(self, other: Status) -> Status {
        if other.rank() > self.rank() { other } else { self }
    }

    pub fn is_incident(self) -> bool {
        matches!(self, Status::Degraded | Status::Down)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::None => "none",
            Status::Degraded => "degraded",
            Status::Down => "down",
        }
    }

    pub fn parse(s: &str) -> Option<Status> {
        Some(match s {
            "ok" => Status::Ok,
            "none" => Status::None,
            "degraded" => Status::Degraded,
            "down" => Status::Down,
            _ => return None,
        })
    }

    /// The English headline for an overall status.
    pub fn message(self) -> &'static str {
        match self {
            Status::Ok => "All systems operational",
            Status::None => "Insufficient recent probe data",
            Status::Degraded => "Some systems experiencing degraded performance",
            Status::Down => "Major outage detected",
        }
    }
}

/// Whether a component is checked signed out or signed in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Guest,
    Auth,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Guest => "guest",
            Kind::Auth => "auth",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "guest" => Some(Kind::Guest),
            "auth" => Some(Kind::Auth),
            _ => None,
        }
    }
}
