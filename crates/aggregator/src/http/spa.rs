//! The embedded frontend. Unknown paths get `index.html`, which picks its
//! page from `location.pathname` (`/`, `/stats`, `/history`, `/console`).

use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::Embed;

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
