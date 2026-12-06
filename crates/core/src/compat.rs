//! Compatibility with how the Go binaries were invoked and configured, so the
//! Rust ones are drop-in replacements under existing systemd units and setup
//! scripts.

use std::time::Duration;

/// Rewrites Go-style single-dash long flags (`-addr x`, `-interval=60s`) to
/// the double-dash form clap expects. Single-letter flags and everything
/// after `--` are left alone.
pub fn go_flags(args: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut rest = false;
    args.into_iter()
        .enumerate()
        .map(|(i, a)| {
            if i == 0 || rest {
                return a;
            }
            if a == "--" {
                rest = true;
                return a;
            }
            let name_len = a.trim_start_matches('-').split('=').next().map_or(0, str::len);
            if a.starts_with('-') && !a.starts_with("--") && name_len >= 2 { format!("-{a}") } else { a }
        })
        .collect()
}

/// Parses the Go duration subset people actually write: `90s`, `5m`,
/// `1h30m`, `500ms`.
pub fn go_duration(s: &str) -> Option<Duration> {
    let mut total = 0f64;
    let mut num = String::new();
    let mut chars = s.trim().chars().peekable();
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

/// Builds a `Cookie` header from a browser cookie export
/// (`[{"name": .., "value": ..}, ..]`, as `BGM_COOKIE_JSON` holds it).
pub fn cookie_from_json(raw: &str) -> Result<Option<String>, serde_json::Error> {
    #[derive(serde::Deserialize)]
    struct C {
        #[serde(alias = "Name")]
        name: String,
        #[serde(alias = "Value")]
        value: String,
    }
    let cs: Vec<C> = serde_json::from_str(raw)?;
    let parts: Vec<String> =
        cs.iter().filter(|c| !c.name.is_empty()).map(|c| format!("{}={}", c.name, c.value)).collect();
    Ok((!parts.is_empty()).then(|| parts.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn flags() {
        assert_eq!(
            go_flags(s(&["bin", "-addr", "127.0.0.1:1", "-interval=60s", "--db-dsn", "x", "-h", "-V"])),
            s(&["bin", "--addr", "127.0.0.1:1", "--interval=60s", "--db-dsn", "x", "-h", "-V"])
        );
        assert_eq!(go_flags(s(&["bin", "--", "-addr"])), s(&["bin", "--", "-addr"]));
        assert_eq!(go_flags(s(&["-weird-argv0"])), s(&["-weird-argv0"]));
    }

    #[test]
    fn cookies() {
        let raw = r#"[{"name":"chii_auth","value":"a b"},{"Name":"chii_sid","Value":"x"},{"name":"","value":"skip"}]"#;
        assert_eq!(cookie_from_json(raw).unwrap().as_deref(), Some("chii_auth=a b; chii_sid=x"));
        assert_eq!(cookie_from_json("[]").unwrap(), None);
        assert!(cookie_from_json("{").is_err());
    }

    #[test]
    fn durations() {
        assert_eq!(go_duration("90s"), Some(Duration::from_secs(90)));
        assert_eq!(go_duration("1h30m"), Some(Duration::from_secs(5400)));
        assert_eq!(go_duration("500ms"), Some(Duration::from_millis(500)));
        assert_eq!(go_duration("5"), None);
        assert_eq!(go_duration("5x"), None);
        assert_eq!(go_duration(""), None);
    }
}
