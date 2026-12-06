//! Console background work: probe agreement and probation, operator notices
//! about their probes, OAuth token refresh, session cleanup.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bgs_core::engine::Standing;
use serde::{Deserialize, Serialize};

use crate::http::App;
use crate::notify::{ADMIN, DM};
use crate::now;
use crate::store::{NewMessage, SealedTokens, WatchedProbe};

const DAY: i64 = 86_400;
/// Probation ends after a day with this many comparable checks…
const PROMOTE_MIN_CHECKS: i64 = 300;
/// …agreeing with the other probes at least this often.
const PROMOTE_MIN_AGREEMENT: f64 = 0.95;
/// Silence before an operator hears their probe went offline.
const OFFLINE_AFTER: i64 = 600;
/// How long a probe may stay outdated before its operator hears of it.
const OUTDATED_GRACE: i64 = DAY;
/// Refresh OAuth tokens this long before they expire.
const REFRESH_AHEAD: i64 = 2 * DAY;
const WATCH_KEY: &str = "console:watch";

pub fn spawn(app: Arc<App>) {
    tokio::spawn(every(
        app.clone(),
        "agreement",
        Duration::from_secs(600),
        Duration::from_secs(30),
        |app| async move { agreement(&app, now()).await },
    ));
    tokio::spawn(every(
        app.clone(),
        "probe watch",
        Duration::from_secs(60),
        Duration::from_secs(45),
        |app| async move { watch(&app, now()).await },
    ));
    tokio::spawn(every(
        app.clone(),
        "oauth refresh",
        Duration::from_secs(3600),
        Duration::from_secs(120),
        |app| async move { refresh_oauth(&app, now()).await },
    ));
    tokio::spawn(every(app, "session purge", Duration::from_secs(3600), Duration::from_secs(300), |app| async move {
        app.store.purge_sessions(now()).await
    }));
}

async fn every<F, Fut>(app: Arc<App>, name: &'static str, period: Duration, first: Duration, f: F)
where
    F: Fn(Arc<App>) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    tokio::time::sleep(first).await;
    let mut tick = tokio::time::interval(period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Err(err) = f(app.clone()).await {
            tracing::warn!(job = name, err = format!("{err:#}"), "console job failed");
        }
    }
}

async fn dm(app: &App, chat: &str, text: String, dedupe: String) -> Result<()> {
    app.notifier.enqueue(NewMessage { chat: Some(chat.into()), ..NewMessage::text(DM, text) }.dedupe(dedupe)).await?;
    Ok(())
}

/// Refreshes the agreement table and ends probation for probes that agreed
/// with the fleet over the last day.
pub async fn agreement(app: &App, now: i64) -> Result<()> {
    let rows = app.store.agreement(now - DAY).await?;
    let map: HashMap<String, (i64, f64)> = rows.into_iter().map(|(p, n, r)| (p, (n, r))).collect();
    for name in app.store.probation_probes(now - DAY).await? {
        let Some(&(n, rate)) = map.get(&name) else { continue };
        if n < PROMOTE_MIN_CHECKS || rate < PROMOTE_MIN_AGREEMENT {
            continue;
        }
        app.store.set_probe_standing(&name, "active").await?;
        app.monitor.set_standing(&name, Standing::Active);
        tracing::info!(probe = name, checks = n, agreement = rate, "probe promoted from probation");
        let pct = format!("{:.1}", rate * 100.0);
        if let Some(chat) = app.store.probe_chat(&name).await? {
            dm(
                app,
                &chat,
                format!("🎉 探针 {name} 已结束试用期：过去 24 小时与其他探针的一致率为 {pct}%，现在起参与状态判定。"),
                format!("promoted:{name}:{now}"),
            )
            .await?;
        }
        app.notifier
            .enqueue(
                NewMessage::text(ADMIN, format!("探针转正：{name}（24 小时一致率 {pct}%，{n} 次可比检测）"))
                    .dedupe(format!("promoted:{name}:{now}")),
            )
            .await?;
    }
    app.console.set_agreement(map);
    Ok(())
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Watch {
    initialized: bool,
    /// Probes announced offline and not back yet.
    offline: BTreeSet<String>,
    outdated: BTreeMap<String, Outdated>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Outdated {
    /// The outdated version, or `v1` for the legacy protocol.
    version: String,
    since: i64,
    notified: bool,
}

/// `major.minor.patch`, ignoring a leading `v` and any pre-release suffix.
fn semver(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.trim().trim_start_matches('v').split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
    Some((it.next()??, it.next().flatten().unwrap_or(0), it.next().flatten().unwrap_or(0)))
}

/// What a probe should upgrade from, if anything.
fn outdated(p: &WatchedProbe, latest: Option<&str>) -> Option<String> {
    if p.protocol == Some(1) {
        return Some("v1".into());
    }
    let have = semver(p.version.as_deref()?)?;
    (have < semver(latest?)?).then(|| p.version.clone().unwrap_or_default())
}

/// Tells operators when their probes go quiet, come back, or fall behind.
pub async fn watch(app: &App, now: i64) -> Result<()> {
    let mut w: Watch = match app.store.get_config(WATCH_KEY).await? {
        Some(raw) => serde_json::from_str(&raw).unwrap_or_default(),
        None => Watch::default(),
    };
    let latest = app.release.read().expect("release lock").as_ref().map(|r| r.version.clone());
    let probes = app.store.watched_probes().await?;
    let names: BTreeSet<String> = probes.iter().map(|p| p.name.clone()).collect();
    w.offline.retain(|p| names.contains(p));
    w.outdated.retain(|p, _| names.contains(p));

    for p in &probes {
        let quiet = now - p.last_seen;
        if p.last_seen > 0 && quiet > OFFLINE_AFTER && !w.offline.contains(&p.name) {
            w.offline.insert(p.name.clone());
            // The first pass only learns what is already offline.
            if w.initialized {
                let mins = quiet / 60;
                let at = bgs_core::notify::format::moment(p.last_seen, now);
                dm(
                    app,
                    &p.chat,
                    format!("🔌 探针 {} 已 {mins} 分钟没有上报（最后一次在北京时间 {at}）。", p.name),
                    format!("offline:{}:{}", p.name, p.last_seen),
                )
                .await?;
            }
        } else if quiet < crate::console::probes::ONLINE_WITHIN && w.offline.remove(&p.name) {
            dm(app, &p.chat, format!("✅ 探针 {} 恢复上报了。", p.name), format!("online:{}:{}", p.name, p.last_seen))
                .await?;
        }

        match outdated(p, latest.as_deref()) {
            None => {
                w.outdated.remove(&p.name);
            }
            Some(version) => {
                let e = w.outdated.entry(p.name.clone()).or_insert(Outdated {
                    version: version.clone(),
                    since: now,
                    notified: false,
                });
                if e.version != version {
                    *e = Outdated { version: version.clone(), since: now, notified: false };
                }
                if !e.notified && now - e.since >= OUTDATED_GRACE {
                    e.notified = true;
                    let text = if version == "v1" {
                        format!(
                            "⬆️ 探针 {} 仍在使用旧版（v1）协议。v1 会继续被接受，但新的错误页识别和凭证检查只对 v2 探针生效，请按 CONTRIBUTING-PROBE.md 换用新探针。",
                            p.name
                        )
                    } else {
                        format!(
                            "⬆️ 探针 {} 运行的版本 {version} 已过时（最新 {}）。开启自动更新，或拉取最新镜像后重启即可。",
                            p.name,
                            latest.as_deref().unwrap_or("?")
                        )
                    };
                    dm(app, &p.chat, text, format!("outdated:{}:{version}", p.name)).await?;
                }
            }
        }
    }
    w.initialized = true;
    app.store.set_config(WATCH_KEY, &serde_json::to_string(&w)?).await?;
    Ok(())
}

/// Keeps stored OAuth tokens fresh. A token that cannot be refreshed is
/// dropped once it expires; the operator signs in again to restore it.
pub async fn refresh_oauth(app: &App, now: i64) -> Result<()> {
    let (Some(oauth), Some(sealer)) = (&app.console.oauth, &app.console.sealer) else { return Ok(()) };
    for t in app.store.oauth_expiring(now + REFRESH_AHEAD).await? {
        let refreshed = async {
            let tokens = oauth.refresh(&sealer.open(&t.refresh)?).await?;
            anyhow::Ok(SealedTokens {
                operator_id: t.operator_id,
                access: sealer.seal(&tokens.access_token)?,
                refresh: sealer.seal(&tokens.refresh_token)?,
                expires_at: now + tokens.expires_in,
            })
        };
        match refreshed.await {
            Ok(new) => {
                app.store.save_oauth(&new, now).await?;
                tracing::info!(operator = t.operator_id, "oauth token refreshed");
            }
            Err(err) if t.expires_at <= now => {
                tracing::warn!(operator = t.operator_id, err = format!("{err:#}"), "oauth token expired; dropped");
                app.store.delete_oauth(t.operator_id).await?;
            }
            Err(err) => tracing::warn!(operator = t.operator_id, err = format!("{err:#}"), "oauth refresh failed"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(semver("v0.3.1"), Some((0, 3, 1)));
        assert_eq!(semver("1.2"), Some((1, 2, 0)));
        assert_eq!(semver("0.4.0-rc.1"), Some((0, 4, 0)));
        assert_eq!(semver("dev"), None);
        let p = |protocol, version: Option<&str>| WatchedProbe {
            name: "x".into(),
            last_seen: 0,
            version: version.map(Into::into),
            protocol,
            chat: "1".into(),
        };
        assert_eq!(outdated(&p(Some(1), None), Some("0.2.0")).as_deref(), Some("v1"));
        assert_eq!(outdated(&p(Some(2), Some("0.1.9")), Some("0.2.0")).as_deref(), Some("0.1.9"));
        assert_eq!(outdated(&p(Some(2), Some("0.2.0")), Some("0.2.0")), None);
        assert_eq!(outdated(&p(Some(2), Some("0.3.0")), Some("0.2.0")), None);
        assert_eq!(outdated(&p(Some(2), Some("dev")), Some("0.2.0")), None);
        assert_eq!(outdated(&p(Some(2), Some("0.1.0")), None), None);
    }
}
