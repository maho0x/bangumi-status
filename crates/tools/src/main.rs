//! Offline tools for Bangumi Status.
//!
//! - `replay`: runs the v2 engine over exported raw checks and compares the
//!   incidents it would have produced with the Go aggregator's archive.
//! - `import-incidents`: rebuilds incident history from an archived dump's
//!   checks, as SQL to apply to the live database.
//! - `gen-ts`: writes the frontend's API types from the Rust wire model.
//! - `release-key` / `sign-release`: the probe self-update signing key and
//!   release manifests.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::PathBuf;

use anyhow::{Context, Result};
use bgs_core::cst;
use bgs_core::engine::{EventKind, Incident, IncidentType, Params, Replay, Standing};
use bgs_core::evidence::{self, Evidence};
use bgs_core::target::{self, ComponentKey};
use bgs_proto::{Kind, Status};
use clap::{Parser, Subcommand};

mod gen_ts;
mod release;

#[derive(Parser)]
#[command(about = "Bangumi Status offline tools")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Replay exported checks through the v2 engine.
    ///
    /// CHECKS is CSV without header: ts,probe,region,domain,kind,status,latency_ms,http_code,err
    /// (the `checks` table's columns in that order). GO_INCIDENTS, optional, is
    /// CSV: domain,kind,start_ts,end_ts,status,peak_down,peak_total.
    Replay {
        checks: PathBuf,
        #[arg(long)]
        go_incidents: Option<PathBuf>,
        /// Only list incidents starting at or after this CST date (YYYY-MM-DD).
        #[arg(long)]
        since: Option<String>,
        /// Print every incident instead of only the summary.
        #[arg(long)]
        list: bool,
    },
    /// Rebuild incident history from an archived dump's raw checks.
    ///
    /// `checks` is dropped after ~35 days, so history older than that only
    /// survives in dumps. Restore one into a scratch database, export its
    /// checks (same CSV as `replay`), and this replays them through the
    /// engine and writes an idempotent SQL upsert for the live database's
    /// `incidents` table. Components come from the dump itself, so retired
    /// targets keep their history. The engine starts cold, so incidents
    /// starting within --warmup of the first sample are skipped: an
    /// overlapping dump that was already warm then contributes them.
    ImportIncidents {
        checks: PathBuf,
        /// Where to write the SQL.
        #[arg(short, long)]
        out: PathBuf,
        /// Minutes after the dump's first sample to ignore.
        #[arg(long, default_value_t = 30)]
        warmup: i64,
    },
    /// Write web/src/lib/api-types.ts.
    GenTs {
        #[arg(default_value = "web/src/lib/api-types.ts")]
        out: PathBuf,
    },
    /// Generate a release signing key. Prints the public key (build probes
    /// with it as BGS_RELEASE_PUBKEY) and the secret (store it only as the
    /// CI secret BGS_RELEASE_SECRET).
    ReleaseKey,
    /// Sign probe binaries and print the release manifest (JSON) the
    /// aggregator serves via PROBE_RELEASE_URL. Writes `<file>.minisig` next
    /// to each binary.
    SignRelease {
        #[arg(long)]
        version: String,
        /// Where the binaries will be downloadable, e.g. a GitHub release's
        /// download URL.
        #[arg(long)]
        base_url: String,
        /// `TARGET=FILE` pairs, e.g. `x86_64-unknown-linux-musl=dist/bgs-probe-x86_64-unknown-linux-musl`.
        #[arg(required = true)]
        files: Vec<String>,
        #[arg(long, env = "BGS_RELEASE_SECRET", hide_env_values = true)]
        secret: String,
    },
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Replay { checks, go_incidents, since, list } => replay(checks, go_incidents, since, list),
        Cmd::ImportIncidents { checks, out, warmup } => import_incidents(checks, out, warmup),
        Cmd::GenTs { out } => gen_ts::write(&out),
        Cmd::ReleaseKey => {
            let key = release::Key::generate();
            println!("BGS_RELEASE_PUBKEY={}", key.public());
            println!("BGS_RELEASE_SECRET={}", key.secret());
            Ok(())
        }
        Cmd::SignRelease { version, base_url, files, secret } => {
            let key = release::Key::from_secret(&secret)?;
            let files: Vec<(String, PathBuf)> = files
                .iter()
                .map(|f| f.split_once('=').map(|(t, p)| (t.to_string(), PathBuf::from(p))).context("want TARGET=FILE"))
                .collect::<Result<_>>()?;
            let refs: Vec<(String, &std::path::Path)> = files.iter().map(|(t, p)| (t.clone(), p.as_path())).collect();
            let m = release::manifest(&key, &version, &base_url, &refs)?;
            println!("{}", serde_json::to_string_pretty(&m)?);
            Ok(())
        }
    }
}

#[derive(serde::Deserialize)]
struct Row {
    ts: i64,
    probe: String,
    region: String,
    domain: String,
    kind: String,
    #[allow(dead_code)]
    status: String,
    /// Empty when NULL in the export.
    latency_ms: Option<i64>,
    http_code: Option<i64>,
    err: String,
}

#[derive(serde::Deserialize)]
struct GoIncident {
    domain: String,
    kind: String,
    start_ts: i64,
    end_ts: i64,
    #[allow(dead_code)]
    status: String,
    #[allow(dead_code)]
    peak_down: i64,
    #[allow(dead_code)]
    peak_total: i64,
}

fn replay(checks: PathBuf, go: Option<PathBuf>, since: Option<String>, list: bool) -> Result<()> {
    let since_ts = match since {
        Some(d) => cst::date_start(d.parse().context("--since must be YYYY-MM-DD")?),
        None => i64::MIN,
    };
    let params = Params::default();
    let standing = |_: &str| Standing::Active;
    let Loaded { replays, last_ts, rows, .. } = load(&checks, false, &standing, &params)?;
    println!("replayed {rows} checks up to {}", fmt_ts(last_ts));

    let go = match go {
        Some(p) => {
            let mut out: BTreeMap<ComponentKey, Vec<GoIncident>> = BTreeMap::new();
            for g in
                csv::ReaderBuilder::new().has_headers(false).from_reader(File::open(p)?).deserialize::<GoIncident>()
            {
                let g = g?;
                let Some(kind) = Kind::parse(&g.kind) else { continue };
                if g.start_ts >= since_ts {
                    out.entry(ComponentKey::new(g.domain.clone(), kind)).or_default().push(g);
                }
            }
            Some(out)
        }
        None => None,
    };

    println!();
    println!(
        "{:<28} {:>8} {:>8} {:>10} {:>10}   credential-invalid probes",
        "component", "go", "v2", "go-min", "v2-min"
    );
    for t in target::ALL {
        let key = t.key();
        let Some(r) = replays.get(&key) else { continue };
        let incidents: Vec<Incident> = collect(r, last_ts).into_iter().filter(|i| i.start_ts >= since_ts).collect();
        let v2_min: i64 = incidents.iter().map(|i| i.duration(last_ts)).sum::<i64>() / 60;
        let (go_n, go_min) = go
            .as_ref()
            .and_then(|g| g.get(&key))
            .map(|gs| (gs.len(), gs.iter().map(|g| (g.end_ts - g.start_ts).max(60)).sum::<i64>() / 60))
            .unwrap_or_default();
        let invalid: Vec<String> = r
            .events
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::CredentialInvalid { probe } => Some(probe.clone()),
                _ => None,
            })
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        println!(
            "{:<28} {:>8} {:>8} {:>10} {:>10}   {}",
            key.to_string(),
            if go.is_some() { go_n.to_string() } else { "-".into() },
            incidents.len(),
            if go.is_some() { go_min.to_string() } else { "-".into() },
            v2_min,
            invalid.join(", ")
        );
        if list {
            for i in &incidents {
                println!(
                    "    {} → {}  {:<9} {:<5} {:>3}/{:<3} {}",
                    fmt_ts(i.start_ts),
                    i.end_ts.map_or_else(|| "ongoing".into(), fmt_ts),
                    i.status.as_str(),
                    i.r#type.as_str(),
                    i.peak_down,
                    i.peak_total,
                    i.reason
                );
            }
        }
    }
    Ok(())
}

/// Raw checks replayed through one engine per component.
struct Loaded<'a> {
    replays: BTreeMap<ComponentKey, Replay<'a>>,
    first_ts: i64,
    last_ts: i64,
    rows: usize,
}

/// Reads exported checks (CSV, no header: ts,probe,region,domain,kind,status,
/// latency_ms,http_code,err) and advances every engine to the last sample.
/// `all` keeps components no longer monitored.
fn load<'a>(
    path: &std::path::Path,
    all: bool,
    standing: &'a dyn Fn(&str) -> Standing,
    params: &'a Params,
) -> Result<Loaded<'a>> {
    let mut l = Loaded { replays: BTreeMap::new(), first_ts: i64::MAX, last_ts: 0, rows: 0 };
    let mut rdr = csv::ReaderBuilder::new().has_headers(false).from_reader(File::open(path)?);
    for row in rdr.deserialize::<Row>() {
        let r = row?;
        let Some(kind) = Kind::parse(&r.kind) else { continue };
        if !all && !target::monitored(&r.domain, kind) {
            continue;
        }
        let status = Status::parse(&r.status).unwrap_or(Status::None);
        let http_code = r.http_code.unwrap_or(0);
        let (class, signature) = evidence::classify_v1(kind, status, http_code, &r.err);
        let ev = Evidence {
            ts: r.ts,
            probe: r.probe,
            region: r.region,
            class,
            latency_ms: r.latency_ms.unwrap_or(0),
            http_code: (http_code != 0).then_some(http_code),
            detail: (!r.err.is_empty()).then_some(r.err),
            signature,
            capable: false,
            cred_fp: None,
        };
        let key = ComponentKey::new(r.domain, kind);
        l.replays.entry(key.clone()).or_insert_with(|| Replay::new(key, 20, standing, params)).observe(ev);
        l.first_ts = l.first_ts.min(r.ts);
        l.last_ts = l.last_ts.max(r.ts);
        l.rows += 1;
    }
    for r in l.replays.values_mut() {
        r.advance(l.last_ts);
    }
    Ok(l)
}

fn import_incidents(checks: PathBuf, out: PathBuf, warmup_min: i64) -> Result<()> {
    let params = Params::default();
    let standing = |_: &str| Standing::Active;
    let l = load(&checks, true, &standing, &params)?;
    anyhow::ensure!(l.rows > 0, "no checks in {}", checks.display());
    let floor = l.first_ts + warmup_min * 60;
    eprintln!(
        "dump covers {} → {} CST ({} components), skipping incidents starting before {}",
        fmt_ts(l.first_ts),
        fmt_ts(l.last_ts),
        l.replays.len(),
        fmt_ts(floor)
    );
    let mut values = Vec::new();
    let mut skipped = 0;
    for (key, r) in &l.replays {
        for inc in collect(r, l.last_ts) {
            if inc.start_ts < floor {
                skipped += 1;
                continue;
            }
            // Still open when the dump ends: close it at its last bad sample;
            // the live engine owns anything that is really still going on.
            let end = inc.end_ts.unwrap_or(inc.last_bad_ts).max(inc.start_ts);
            values.push(format!(
                "  ({},{},{},{},{},{},{},{},{},{},'import')",
                lit(&key.domain),
                lit(key.kind.as_str()),
                inc.start_ts,
                end,
                lit(inc.status.as_str()),
                inc.peak_down,
                inc.peak_total,
                lit(inc.r#type.as_str()),
                lit(&inc.reason),
                end
            ));
        }
    }
    eprintln!("{} incidents ({skipped} skipped inside the warm-up)", values.len());
    let mut sql = String::from(
        "-- Incident history rebuilt from an archived checks dump by `bgs-tools import-incidents`.\n\
         -- Idempotent: re-running only extends windows, never duplicates them.\n\
         -- Rows the live engine owns (source = 'engine') are left alone.\n",
    );
    if !values.is_empty() {
        sql += "BEGIN;\nINSERT INTO incidents (domain, kind, start_ts, end_ts, status, peak_down, peak_total, type, reason, resolved_ts, source) VALUES\n";
        sql += &values.join(",\n");
        sql += "\nON CONFLICT (domain, kind, start_ts) DO UPDATE SET
  end_ts      = GREATEST(incidents.end_ts, excluded.end_ts),
  resolved_ts = GREATEST(incidents.resolved_ts, excluded.resolved_ts),
  status      = CASE WHEN 'down' IN (incidents.status, excluded.status) THEN 'down' ELSE excluded.status END,
  peak_down   = GREATEST(incidents.peak_down, excluded.peak_down),
  peak_total  = GREATEST(incidents.peak_total, excluded.peak_total)
WHERE incidents.source <> 'engine';
COMMIT;
";
    }
    std::fs::write(&out, sql).with_context(|| format!("write {}", out.display()))?;
    eprintln!("wrote {}", out.display());
    Ok(())
}

/// A SQL string literal.
fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Final state of every incident the replay produced, oldest first.
fn collect(r: &Replay<'_>, now: i64) -> Vec<Incident> {
    let mut by_start: BTreeMap<(i64, IncidentType), Incident> = BTreeMap::new();
    for e in &r.events {
        if let Some(inc) = &e.incident {
            by_start.insert((inc.start_ts, inc.r#type), inc.clone());
        }
    }
    for inc in [r.engine.open_incident(), r.engine.open_slow_incident()].into_iter().flatten() {
        by_start.insert((inc.start_ts, inc.r#type), inc.clone());
    }
    let _ = now;
    by_start.into_values().collect()
}

fn fmt_ts(ts: i64) -> String {
    let date = cst::date(ts);
    let secs = ts - cst::day_start(ts);
    format!("{} {:02}:{:02}:{:02}", &date.to_string()[5..], secs / 3600, secs / 60 % 60, secs % 60)
}
