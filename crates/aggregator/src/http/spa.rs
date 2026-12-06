//! The embedded frontend and probe installer. Unknown paths get
//! `index.html`, which picks its page from `location.pathname` (`/`, `/stats`,
//! `/history`, `/console`).

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::Embed;

use super::App;

#[derive(Embed)]
#[folder = "../../web/dist"]
struct Site;

pub async fn serve(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if !path.is_empty()
        && let Some(file) = Site::get(path)
    {
        let mut res = file.data.into_owned().into_response();
        let h = res.headers_mut();
        if let Ok(v) = HeaderValue::from_str(file.metadata.mimetype()) {
            h.insert(header::CONTENT_TYPE, v);
        }
        if path.starts_with("assets/") {
            // Content-hashed by Vite.
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=31536000, immutable"));
        }
        return res;
    }
    match Site::get("index.html") {
        Some(file) => {
            let mut res = file.data.into_owned().into_response();
            let h = res.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            res
        }
        None => (StatusCode::NOT_FOUND, "frontend not built (run `npm run build` in web/)").into_response(),
    }
}

/// `scripts/setup-probe.sh`, served as `/install-probe.sh`.
const INSTALLER: &str = include_str!("../../../../scripts/setup-probe.sh");

/// The line of [`INSTALLER`] that names the aggregator a probe reports to
/// when `AGG_URL` is not given.
fn default_line(url: &str) -> String {
    format!("\nDEFAULT_AGG_URL={url}\n")
}

/// The probe installer, defaulting to this aggregator, so
/// `curl -fsSL <PUBLIC_URL>/install-probe.sh | sudo PROBE_TOKEN=… bash` needs
/// nothing else.
pub fn installer_for(public_url: &str) -> String {
    // PUBLIC_URL lands in a shell script: substitute only plain URLs.
    let plain = public_url.bytes().all(|b| b.is_ascii_alphanumeric() || b":/._-".contains(&b));
    if !plain {
        return INSTALLER.to_string();
    }
    INSTALLER.replacen(&default_line(bgs_proto::DEFAULT_AGG_URL), &default_line(public_url), 1)
}

pub async fn installer(State(app): State<Arc<App>>) -> Response {
    let mut res = installer_for(&app.cfg.public_url).into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_defaults_to_this_aggregator() {
        let marker = default_line(bgs_proto::DEFAULT_AGG_URL);
        assert_eq!(INSTALLER.matches(&marker).count(), 1, "setup-probe.sh must keep exactly one {marker:?}");
        let s = installer_for("https://isbgm.live");
        assert!(s.contains("\nDEFAULT_AGG_URL=https://isbgm.live\n") && !s.contains(&marker));
        assert_eq!(installer_for(bgs_proto::DEFAULT_AGG_URL), INSTALLER);
        assert_eq!(installer_for("https://x.example/$(id)"), INSTALLER, "never splice odd characters");
    }
}
