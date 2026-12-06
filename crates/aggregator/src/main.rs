//! Receives probe results, decides component status, serves the status page
//! and its API, and announces outages.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use bgs_core::engine::Params;
use clap::Parser;
use tokio::time::{MissedTickBehavior, interval, sleep};

use bgs_aggregator::http::{self, App};
use bgs_aggregator::monitor::{Monitor, TICK_S};
use bgs_aggregator::status::StatusService;
use bgs_aggregator::store::{self, Store};
use bgs_aggregator::{config, console, notify, now, wiki};

/// How long raw checks are kept; incident history outlives them.
const RETENTION_S: i64 = 35 * 86_400;
/// How long delivered notifications stay in the outbox.
const OUTBOX_RETENTION_S: i64 = 90 * 86_400;
/// How long in-flight requests get to finish after SIGTERM.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// Ingest-triggered refreshes closer together than this are coalesced.
const REFRESH_DEBOUNCE: Duration = Duration::from_secs(2);

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Listen address.
    #[arg(long, default_value = ":8080")]
    addr: String,
    /// Database DSN (postgres://...).
    #[arg(long, env = "DB_DSN", default_value = "", hide_env_values = true)]
    db_dsn: String,
}

#[tokio::main]
async fn main() {
    init_tracing();
    if let Err(err) = run(Args::parse_from(bgs_core::compat::go_flags(std::env::args()))).await {
        tracing::error!(err = format!("{err:#}"), "aggregator failed");
        std::process::exit(1);
    }
}

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_env("LOG").unwrap_or_else(|_| EnvFilter::new("info,sqlx=warn"));
    // Colour only on a terminal: journald would store the escape codes.
    let fmt = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()));
    if std::env::var("LOG_FORMAT").as_deref() == Ok("json") { fmt.json().init() } else { fmt.init() }
}

async fn run(args: Args) -> Result<()> {
    let cfg = config::Config::from_env(args.addr, args.db_dsn)?;
    if !cfg.token_prefixes.is_empty() {
        tracing::info!(count = cfg.token_prefixes.len(), "loaded third-party tokens (prefix-namespaced)");
    }
    let store = Store::open(&cfg.db_dsn).await?;
    tracing::info!(dsn = store::redact_dsn(&cfg.db_dsn), "database ready");
    let now = now();
    // Inserts fail without a partition for the current day.
    store.ensure_partitions(now, 2).await?;

    let monitor = Monitor::start(store.clone(), Params::default(), now).await?;
    let status = StatusService::new(store.clone(), monitor.clone(), cfg.status_cache_path.clone());
    let last_online = store.latest_online().await.unwrap_or(0);
    let notifier = bgs_aggregator::notify::start(&cfg, store.clone(), monitor.clone(), status.clone())?;
    let app = App::new(cfg.clone(), store.clone(), monitor.clone(), status.clone(), notifier, last_online);

    // Raised once on SIGTERM/Ctrl-C. The server stops accepting at once but
    // only waits SHUTDOWN_GRACE for open connections: SSE streams never end
    // on their own, and every second spent waiting is downtime.
    let (stop_tx, stop) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = stop_tx.send(true);
    });
    tokio::spawn(engine_loop(app.clone()));
    tokio::spawn(refresh_loop(app.clone()));
    tokio::spawn(housekeeping(app.clone()));
    if let Some(url) = cfg.probe_release_url.clone() {
        let client = bgs_aggregator::net::http_client(&cfg.bangumi_user_agent, true)?;
        tokio::spawn(bgs_aggregator::release::run(app.clone(), url, client));
    }
    match &cfg.bangumi_cookie {
        Some(cookie) => {
            let client = bgs_aggregator::net::http_client(&cfg.bangumi_user_agent, false)?;
            let (url, every) = (cfg.wiki_stats_url.clone(), cfg.wiki_stats_interval);
            tokio::spawn(wiki::stats(store.clone(), client, url, cookie.clone(), every));
        }
        None => tracing::info!("wiki stats scraper disabled: BGM_COOKIE or BGM_COOKIE_JSON is required"),
    }
    if app.notifier.has(notify::ONEBOT) && cfg.onebot_group_id.is_some() {
        let client = bgs_aggregator::net::http_client(&cfg.bangumi_user_agent, false)?;
        let (url, every) = (cfg.wiki_topics_url.clone(), cfg.wiki_topics_interval);
        tokio::spawn(wiki::topics(store.clone(), client, url, every, app.notifier.clone()));
        tracing::info!(interval_s = every.as_secs(), "wiki topics watcher enabled");
    }
    if let Err(err) = console::reload_catalog(&app).await {
        tracing::warn!(err = format!("{err:#}"), "loading error signatures; using the built-in catalog");
    }
    if cfg.console_enabled() {
        if cfg.app_secret_key.is_none() {
            tracing::warn!(
                "APP_SECRET_KEY unset: operators' OAuth tokens are not kept, so they cannot be shared with probes"
            );
        }
        console::jobs::spawn(app.clone());
        match (&cfg.telegram_token, cfg.telegram_bot_commands, cfg.notify_dry_run) {
            (Some(token), true, false) => {
                let bot = bgs_aggregator::notify::telegram::Bot::new(
                    bgs_aggregator::net::http_client(&cfg.bangumi_user_agent, false)?,
                    token,
                );
                tokio::spawn(console::bot::run(app.clone(), bot));
            }
            (Some(_), true, true) => tracing::info!("telegram bot commands off under NOTIFY_DRY_RUN"),
            _ => {}
        }
        tracing::info!(admins = cfg.admin_bgm_user_ids.len(), "operator console enabled");
    }

    let addr = listen_addr(&cfg.addr)?;
    let listener = tokio::net::TcpListener::bind(addr).await.with_context(|| format!("listen on {addr}"))?;
    tracing::info!(%addr, "listening");
    let stopped = |mut rx: tokio::sync::watch::Receiver<bool>| async move {
        let _ = rx.wait_for(|s| *s).await;
    };
    let server = axum::serve(listener, http::router(app).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(stopped(stop.clone()));
    let deadline = async {
        stopped(stop).await;
        tokio::time::sleep(SHUTDOWN_GRACE).await;
    };
    tokio::select! {
        r = std::future::IntoFuture::into_future(server) => r?,
        () = deadline => tracing::info!("closing connections still open after the grace period"),
    }
    tracing::info!("shut down");
    Ok(())
}

/// Accepts Go-style `:8080` as well as `host:port`.
fn listen_addr(s: &str) -> Result<SocketAddr> {
    let s = if s.starts_with(':') { format!("0.0.0.0{s}") } else { s.to_string() };
    s.parse().with_context(|| format!("invalid listen address {s:?}"))
}

/// The evaluation clock. Ticks are aligned to wall-clock multiples of
/// [`TICK_S`] so restarts and replays agree on evaluation instants.
async fn engine_loop(app: Arc<App>) {
    loop {
        let now = now();
        let next = (now / TICK_S + 1) * TICK_S;
        sleep(Duration::from_secs((next - now) as u64)).await;
        match app.monitor.tick(next).await {
            Ok(events) => {
                if events.iter().any(|e| e.event.incident.is_some()) {
                    app.status.invalidate_history().await;
                    app.incident_pages.clear();
                    app.feeds.clear();
                }
                app.refresh.notify_one();
            }
            Err(err) => tracing::error!(err = format!("{err:#}"), "engine tick failed"),
        }
    }
}

/// Keeps the snapshot fresh: on every engine tick and ingest, coalesced, and
/// at least every 20 s.
async fn refresh_loop(app: Arc<App>) {
    loop {
        if let Err(err) = app.status.refresh(now()).await {
            tracing::error!(err = format!("{err:#}"), "status refresh failed");
        }
        sleep(REFRESH_DEBOUNCE).await;
        let _ = tokio::time::timeout(Duration::from_secs(TICK_S as u64), app.refresh.notified()).await;
    }
}

/// Partitions and retention every 6 h, reactions hourly, traffic each minute.
async fn housekeeping(app: Arc<App>) {
    let mut minute = interval(Duration::from_secs(60));
    minute.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut n: u64 = 0;
    loop {
        minute.tick().await;
        http::record_traffic(&app).await;
        if n.is_multiple_of(60) {
            http::purge_reactions(&app).await;
        }
        if n.is_multiple_of(360) {
            let now = now();
            if let Err(err) = app.store.ensure_partitions(now, 2).await {
                tracing::error!(%err, "ensure partitions");
            }
            match app.store.drop_partitions_before(now - RETENTION_S).await {
                Ok(0) => {}
                Ok(n) => tracing::info!(count = n, "retention: dropped partitions"),
                Err(err) => tracing::error!(%err, "retention"),
            }
            if let Err(err) = app.store.purge_outbox(now - OUTBOX_RETENTION_S).await {
                tracing::error!(%err, "outbox retention");
            }
        }
        n += 1;
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}
