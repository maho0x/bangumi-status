//! `GET /api/feed.atom`: every non-ok day of the 30-day strip, newest first.

use std::fmt::Write as _;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use bgs_proto::Status;
use bgs_proto::api::Overall;

use super::{App, raw, text};

pub async fn atom(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let h = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let scheme = match h("x-forwarded-proto") {
        p @ ("http" | "https") => p,
        _ => "https",
    };
    let host = [h("x-forwarded-host"), h("host")].into_iter().find(|v| valid_host(v)).unwrap_or("localhost");
    let base = format!("{scheme}://{host}");
    if let Some(body) = app.feeds.get(&base) {
        return raw("application/atom+xml; charset=utf-8", "public, max-age=300", body);
    }
    let Some(overall) = app.status.get() else {
        return text(StatusCode::SERVICE_UNAVAILABLE, "status cache is warming up");
    };
    let body = bytes::Bytes::from(build(&base, host, &overall, super::now()));
    app.feeds.put(base, body.clone());
    raw("application/atom+xml; charset=utf-8", "public, max-age=300", body)
}

struct Entry {
    id: String,
    title: String,
    updated: String,
    summary: String,
}

pub fn build(base: &str, host: &str, o: &Overall, now: i64) -> String {
    let mut entries = Vec::new();
    for c in &o.components {
        for b in &c.days {
            if b.total == 0 || b.status == Status::Ok {
                continue;
            }
            let Ok(day) = b.day.parse::<jiff::civil::Date>() else { continue };
            let sev = if b.status == Status::Down { "Service disruption" } else { "Degraded performance" };
            let summary = format!(
                "{sev} on {}. {} down, {} degraded, {} ok of {} checks ({:.1}% uptime).",
                b.day,
                b.down,
                b.degrade,
                b.total - b.down - b.degrade,
                b.total,
                b.uptime
            );
            // End of day (UTC, as Go wrote it) so the latest day sorts first.
            let updated = format!("{day}T23:59:59Z");
            entries.push(Entry {
                id: format!("tag:{host},{}:{}/{}", b.day, c.domain, c.kind.as_str()),
                title: format!("{sev} — {}", c.label),
                updated,
                summary,
            });
        }
    }
    entries.sort_by(|a, b| b.updated.cmp(&a.updated));
    entries.truncate(50);

    let updated = rfc3339(if o.updated_at > 0 { o.updated_at } else { now });
    let mut s = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    s.push_str("<feed xmlns=\"http://www.w3.org/2005/Atom\">\n");
    s.push_str("  <title>Bangumi Status · Incidents</title>\n");
    let _ = writeln!(
        s,
        "  <link href=\"{}\" rel=\"self\" type=\"application/atom+xml\"></link>",
        esc(&format!("{base}/api/feed.atom"))
    );
    let _ = writeln!(s, "  <link href=\"{}\" rel=\"alternate\" type=\"text/html\"></link>", esc(&format!("{base}/")));
    let _ = writeln!(s, "  <id>{}</id>", esc(&format!("tag:{host}:feed")));
    let _ = writeln!(s, "  <updated>{updated}</updated>");
    s.push_str("  <author>\n    <name>Bangumi Status</name>\n  </author>\n");
    for e in &entries {
        s.push_str("  <entry>\n");
        let _ = writeln!(s, "    <id>{}</id>", esc(&e.id));
        let _ = writeln!(s, "    <title>{}</title>", esc(&e.title));
        let _ = writeln!(
            s,
            "    <link href=\"{}\" rel=\"alternate\" type=\"text/html\"></link>",
            esc(&format!("{base}/history"))
        );
        let _ = writeln!(s, "    <updated>{}</updated>", e.updated);
        let _ = writeln!(s, "    <summary type=\"text\">{}</summary>", esc(&e.summary));
        let _ = writeln!(s, "    <content type=\"text\">{}</content>", esc(&e.summary));
        s.push_str("  </entry>\n");
    }
    s.push_str("</feed>\n");
    s
}

fn rfc3339(ts: i64) -> String {
    jiff::Timestamp::from_second(ts).map(|t| t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()).unwrap_or_default()
}

/// Escapes like Go's `encoding/xml`.
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&#34;"),
            '\'' => out.push_str("&#39;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
    out
}

/// Rejects header values with characters illegal in a host name, preventing
/// host-header injection via `X-Forwarded-Host`.
fn valid_host(h: &str) -> bool {
    !h.is_empty() && h.len() <= 253 && h.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b':'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        assert!(valid_host("bgm-status.ry.mk"));
        assert!(valid_host("127.0.0.1:8080"));
        assert!(!valid_host("evil.com/<x>"));
        assert!(!valid_host(""));
    }

    #[test]
    fn escaping() {
        assert_eq!(esc("a&b<\"c\">"), "a&amp;b&lt;&#34;c&#34;&gt;");
    }
}
