use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use bgs_core::region;
use bgs_core::target::{Catalog, MARKER_LOGOUT};
use bgs_probe::agg::{Aggregator, Reply};
use bgs_probe::check::{Checker, Compiled, Credentials};
use bgs_probe::config::{Args, Config};
use bgs_probe::update::Updater;
use bgs_probe::{VERSION, legacy};
use bgs_proto::Kind;
use bgs_proto::v2::{Credential, Plan, PlanTarget, Report};
use clap::Parser;
use tokio::time::{MissedTickBehavior, interval};

/// Per-request timeout of the built-in plan.
const TIMEOUT_MS: u32 = 15_000;
/// A whole round never takes longer than this.
const ROUND_DEADLINE: Duration = Duration::from_secs(45);
/// How often a probe speaking v1 checks whether the aggregator learned v2.
const V2_RECHECK: Duration = Duration::from_secs(600);
/// How often the plan is refetched even when reports say it is current.
const PLAN_REFRESH: Duration = Duration::from_secs(1800);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Protocol {
    /// Not known yet: try v2, fall back to v1 on 404.
    Unknown,
    V2,
    V1,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        // Colour only on a terminal: journald would store the escape codes.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .init();
    let args = Args::parse_from(bgs_core::compat::go_flags(std::env::args()));
    if let Err(err) = run(args).await {
        tracing::error!(err = format!("{err:#}"), "probe failed");
        std::process::exit(1);
    }
}

async fn run(args: Args) -> Result<()> {
    let cfg = Config::from_env()?;
    let mut updater = Updater::new(cfg.auto_update)?;
    if !args.once {
        updater.hand_over();
    }
    let creds = Credentials { cookie: cfg.cookie.clone(), api_token: cfg.api_token.clone() };
    let mode = match (&creds.cookie, &creds.api_token) {
        _ if args.main_auth_only => "main-auth-only",
        (None, None) => "guest-only (no BGM_COOKIE / BGM_API_TOKEN)",
        _ => "auth+guest",
    };
    if args.main_auth_only && creds.cookie.is_none() {
        anyhow::bail!("--main-auth-only requires BGM_COOKIE or BGM_COOKIE_JSON");
    }
    let has_cookie = creds.cookie.is_some();

    let checker = Arc::new(Checker::new(cfg.user_agent.clone(), creds)?);
    let agg = Aggregator::new(cfg.base_url.clone(), cfg.token.clone(), cfg.id.clone())?;
    let only = move |t: &PlanTarget| {
        !args.main_auth_only
            || (t.kind == Kind::Auth
                && t.credential == Credential::Cookie
                && matches!(t.domain.as_str(), "bgm.tv" | "bangumi.tv"))
    };

    if args.once {
        let plan = Arc::new(Compiled::new(builtin_plan()));
        let obs = checker.round(&plan, &only).await;
        println!("{}", serde_json::to_string_pretty(&obs)?);
        let id = cfg.id.as_deref().unwrap_or("(unset)");
        let v1 = legacy::payload(id, cfg.region.as_deref().unwrap_or(""), &obs);
        for r in &v1.results {
            eprintln!("{:<16} {:<5} {:<8} {:>5}ms {}", r.domain, r.kind.as_str(), r.status.as_str(), r.latency, r.err);
        }
        return Ok(());
    }

    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let (id, region, mut prefetched) = tokio::select! {
        r = identify(&agg, &cfg) => r?,
        _ = &mut shutdown => return Ok(()),
    };
    tracing::info!(
        version = VERSION,
        target = bgs_probe::TARGET,
        id,
        region,
        identity = if prefetched.is_some() { "aggregator" } else { "env" },
        agg = cfg.base_url,
        mode,
        "probe starting"
    );
    if !has_cookie {
        tracing::warn!(
            "no BGM_COOKIE: checking public pages only. The signed-in pages of bgm.tv and bangumi.tv, \
             the checks that raise alerts, need BGM_COOKIE and BGM_USER_AGENT from your own browser"
        );
    } else if std::env::var_os("BGM_USER_AGENT").is_none() {
        tracing::warn!(
            "BGM_COOKIE without BGM_USER_AGENT: use the browser's User-Agent, or Bangumi may refuse the session"
        );
    }

    let mut protocol = Protocol::Unknown;
    let mut plan = Arc::new(Compiled::new(builtin_plan()));
    let mut fetched: Option<Instant> = None;
    let mut want_plan = true;
    let mut every = args.interval.unwrap_or(Duration::from_secs(plan.plan.interval_s.into()));
    let mut ticker = new_ticker(every);

    loop {
        tokio::select! {
            _ = &mut shutdown => {
                tracing::info!("shutting down");
                return Ok(());
            }
            _ = ticker.tick() => {}
        }

        // Keep the plan current. A v1 aggregator is re-asked now and then, so
        // a probe deployed before the cutover switches by itself.
        let stale =
            fetched.is_none_or(|at| at.elapsed() >= if protocol == Protocol::V1 { V2_RECHECK } else { PLAN_REFRESH });
        if want_plan || stale {
            let got = match prefetched.take() {
                Some(p) => Ok(Reply::Ok(p)),
                None => agg.plan().await,
            };
            match got {
                Ok(Reply::Ok(p)) => {
                    if protocol != Protocol::V2 {
                        tracing::info!(rev = p.rev, targets = p.targets.len(), "aggregator speaks v2");
                    } else if p.rev != plan.plan.rev {
                        tracing::info!(rev = p.rev, "plan updated");
                    }
                    if let Some(named) = p.probe.as_deref().filter(|n| *n != id) {
                        tracing::warn!(
                            id,
                            token_for = named,
                            "PROBE_ID differs from the probe this token was issued for; reports will be refused"
                        );
                    }
                    if let Some(latest) = &p.latest {
                        updater.offer(latest).await;
                    }
                    protocol = Protocol::V2;
                    plan = Arc::new(Compiled::new(p));
                    want_plan = false;
                }
                Ok(Reply::NoV2) => {
                    if protocol != Protocol::V1 {
                        tracing::info!("aggregator has no v2 endpoints; reporting with the v1 protocol");
                    }
                    protocol = Protocol::V1;
                    plan = Arc::new(Compiled::new(builtin_plan()));
                    want_plan = false;
                }
                Ok(Reply::Rejected(msg)) => {
                    tracing::warn!(msg, "plan refused: the token was rejected; keeping the current plan")
                }
                Err(err) => tracing::warn!(err = format!("{err:#}"), "plan fetch failed; keeping the current plan"),
            }
            fetched = Some(Instant::now());
            let want = args.interval.unwrap_or(Duration::from_secs(plan.plan.interval_s.max(10).into()));
            if want != every {
                every = want;
                ticker = new_ticker(every);
                ticker.tick().await;
            }
        }

        let obs = match tokio::time::timeout(ROUND_DEADLINE, checker.round(&plan, &only)).await {
            Ok(obs) => obs,
            Err(_) => {
                tracing::warn!("round exceeded its deadline");
                continue;
            }
        };
        let (n, failed) = (obs.len(), obs.iter().filter(|o| o.error.is_some()).count());
        let sent = if protocol == Protocol::V1 {
            agg.ingest(&legacy::payload(&id, &region, &obs)).await
        } else {
            let report = Report {
                probe: id.clone(),
                region: region.clone(),
                version: VERSION.into(),
                target: bgs_probe::TARGET.into(),
                plan_rev: plan.plan.rev,
                results: obs.clone(),
            };
            match agg.report(&report).await {
                Ok(Reply::Ok(ack)) => {
                    want_plan |= ack.plan_rev != plan.plan.rev;
                    Ok(())
                }
                Ok(Reply::NoV2) => {
                    protocol = Protocol::V1;
                    want_plan = false;
                    fetched = Some(Instant::now());
                    tracing::info!("aggregator has no v2 endpoints; reporting with the v1 protocol");
                    agg.ingest(&legacy::payload(&id, &region, &obs)).await
                }
                Ok(Reply::Rejected(msg)) => {
                    Err(anyhow::anyhow!("token rejected ({msg}); reissue it in the console if it was rotated"))
                }
                Err(err) => Err(err),
            }
        };
        match sent {
            Ok(()) => tracing::info!(checks = n, transport_errors = failed, protocol = ?protocol, "tick"),
            Err(err) => tracing::warn!(err = format!("{err:#}"), "send failed"),
        }
    }
}

/// The longest wait between attempts to learn this probe's identity.
const IDENTIFY_MAX_WAIT: Duration = Duration::from_secs(300);

/// Who this probe is. `PROBE_ID` and `REGION` from the env win; whatever is
/// missing comes from the plan, which names the probe a console-issued token
/// belongs to. Returns that plan too, so the first round needs no refetch.
async fn identify(agg: &Aggregator, cfg: &Config) -> Result<(String, String, Option<Plan>)> {
    if let (Some(id), Some(region)) = (&cfg.id, &cfg.region) {
        return Ok((id.clone(), region.clone(), None));
    }
    let mut wait = Duration::from_secs(10);
    loop {
        match agg.plan().await {
            Ok(Reply::Ok(p)) => {
                if let (Some(id), Some(named)) = (&cfg.id, &p.probe)
                    && id != named
                {
                    bail!(
                        "PROBE_ID is {id:?} but this token was issued for {named:?}; drop PROBE_ID or use that probe's token"
                    );
                }
                let id = cfg.id.clone().or_else(|| p.probe.clone());
                let region = cfg.region.clone().or_else(|| p.region.as_deref().and_then(region::normalize));
                let (Some(id), Some(region)) = (id, region) else {
                    bail!("the aggregator did not say which probe this token belongs to; set PROBE_ID and REGION");
                };
                return Ok((id, region, Some(p)));
            }
            Ok(Reply::NoV2) => {
                bail!("this aggregator predates the v2 protocol and cannot name the probe; set PROBE_ID and REGION")
            }
            Ok(Reply::Rejected(msg)) => {
                bail!("PROBE_TOKEN was rejected ({msg}); check it, or issue a new one at {}/console", cfg.base_url)
            }
            Err(err) => {
                tracing::warn!(err = format!("{err:#}"), retry_in = ?wait, "cannot reach the aggregator to learn this probe's id");
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(IDENTIFY_MAX_WAIT);
            }
        }
    }
}

/// The plan a probe uses until the aggregator sends one, and while it speaks
/// only v1: the compiled-in target list and signatures.
fn builtin_plan() -> Plan {
    let (targets, signatures, captures) = Catalog::default().plan_targets(TIMEOUT_MS);
    debug_assert!(signatures.iter().any(|s| s.name == MARKER_LOGOUT));
    Plan {
        rev: 0,
        interval_s: 60,
        targets,
        signatures,
        captures,
        latest: None,
        bearer: None,
        probe: None,
        region: None,
    }
}

fn new_ticker(every: Duration) -> tokio::time::Interval {
    let mut t = interval(every);
    t.set_missed_tick_behavior(MissedTickBehavior::Delay);
    t
}

async fn shutdown_signal() {
    let term = async {
        #[cfg(unix)]
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
            return;
        }
        std::future::pending::<()>().await
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term => {}
    }
}
