//! The 30-day strip. Uptime is time-weighted from incident windows, so it can
//! never disagree with the incident list (the Go aggregator recomputed a
//! per-minute quorum in SQL and then overlaid the walk to patch the gaps).

use std::collections::BTreeMap;

use bgs_proto::Status;
use bgs_proto::api::DayBucket;

use crate::cst;

/// A failure window. Ongoing incidents end at `now`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    pub start: i64,
    pub end: i64,
    pub status: Status,
}

/// Raw check counts for one CST day (informational, shown in the tooltip).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DayCounts {
    pub total: i64,
    pub down: i64,
    pub degrade: i64,
}

/// Builds `days` buckets, oldest first, ending with the CST day containing
/// `now`, plus the overall uptime across days that have data. `counts` is
/// keyed by each day's start ([`cst::day_start`]).
pub fn strip(days: u32, now: i64, windows: &[Window], counts: &BTreeMap<i64, DayCounts>) -> (Vec<DayBucket>, f64) {
    let merged = merge(windows);
    let today = cst::day_start(now);
    let (mut up_s, mut seen_s) = (0i64, 0i64);
    let buckets = (0..days as i64)
        .rev()
        .map(|back| {
            let start = today - back * cst::DAY_S;
            let end = (start + cst::DAY_S).min(now.max(start));
            let mut b = DayBucket { day: cst::day_label(start), ..DayBucket::default() };
            let Some(c) = counts.get(&start).filter(|c| c.total > 0) else {
                return b;
            };
            (b.total, b.down, b.degrade) = (c.total, c.down, c.degrade);
            let elapsed = (end - start).max(1);
            let bad: i64 = merged.iter().map(|w| (w.end.min(end) - w.start.max(start)).max(0)).sum();
            b.uptime = 100.0 * (elapsed - bad.min(elapsed)) as f64 / elapsed as f64;
            b.status = windows
                .iter()
                .filter(|w| w.start < start + cst::DAY_S && w.end >= start)
                .fold(Status::Ok, |acc, w| acc.worst(w.status));
            up_s += elapsed - bad.min(elapsed);
            seen_s += elapsed;
            b
        })
        .collect();
    let overall = if seen_s > 0 { 100.0 * up_s as f64 / seen_s as f64 } else { 0.0 };
    (buckets, overall)
}

/// One minute's failed checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BadMinute {
    /// Start of the minute (unix seconds, multiple of 60).
    pub minute: i64,
    pub down: i64,
    pub degrade: i64,
}

/// Builds per-day counts from conclusive-check totals (keyed by CST day
/// start) and failed checks per minute. Failures count only in minutes that
/// overlap an incident window, so the tooltip never reports failures on a day
/// the component was up.
pub fn day_counts(totals: &BTreeMap<i64, i64>, bad: &[BadMinute], windows: &[Window]) -> BTreeMap<i64, DayCounts> {
    let merged = merge(windows);
    let mut out: BTreeMap<i64, DayCounts> =
        totals.iter().map(|(day, total)| (*day, DayCounts { total: *total, ..DayCounts::default() })).collect();
    for b in bad {
        // The last merged window starting before the minute ends.
        let i = merged.partition_point(|w| w.start < b.minute + 60);
        let inside = i > 0 && merged[i - 1].end >= b.minute;
        if !inside {
            continue;
        }
        if let Some(c) = out.get_mut(&cst::day_start(b.minute)) {
            c.down += b.down;
            c.degrade += b.degrade;
        }
    }
    out
}

/// Merges overlapping windows (ignoring severity) so no second is counted
/// twice.
fn merge(windows: &[Window]) -> Vec<Window> {
    let mut ws: Vec<Window> = windows.iter().copied().filter(|w| w.end > w.start).collect();
    ws.sort_by_key(|w| w.start);
    let mut out: Vec<Window> = Vec::with_capacity(ws.len());
    for w in ws {
        match out.last_mut() {
            Some(last) if w.start <= last.end => last.end = last.end.max(w.end),
            _ => out.push(w),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_count_only_inside_windows() {
        let day = 1_796_486_400;
        // Starts mid-minute, like an engine incident opened by a check at :30.
        let windows = [Window { start: day + 3570, end: day + 7200, status: Status::Down }];
        let totals = BTreeMap::from([(day, 1000)]);
        let bad = [
            BadMinute { minute: day + 600, down: 1, degrade: 0 }, // lone probe, no incident
            BadMinute { minute: day + 3480, down: 7, degrade: 0 }, // the minute before
            BadMinute { minute: day + 3540, down: 2, degrade: 0 }, // the minute holding the start
            BadMinute { minute: day + 5400, down: 5, degrade: 1 },
            BadMinute { minute: day + 7200, down: 3, degrade: 0 }, // the end second
            BadMinute { minute: day + 7260, down: 9, degrade: 9 }, // after
        ];
        let c = day_counts(&totals, &bad, &windows);
        assert_eq!(c[&day], DayCounts { total: 1000, down: 10, degrade: 1 });
    }

    #[test]
    fn time_weighted_and_overlap_safe() {
        let day = 1_796_486_400; // 2026-12-06 00:00 CST
        let now = day + 12 * 3600; // noon
        let windows = [
            Window { start: day + 3600, end: day + 2 * 3600, status: Status::Degraded },
            // Overlaps the first by half an hour; must not double count.
            Window { start: day + 5400, end: day + 3 * 3600, status: Status::Down },
            // Previous day, spilling 10 minutes past midnight.
            Window { start: day - 600, end: day + 600, status: Status::Degraded },
        ];
        let counts = BTreeMap::from([
            (day, DayCounts { total: 100, down: 3, degrade: 2 }),
            (day - cst::DAY_S, DayCounts { total: 50, ..Default::default() }),
        ]);
        let (b, overall) = strip(3, now, &windows, &counts);
        assert_eq!(b.len(), 3);
        assert_eq!((b[0].day.as_str(), b[0].total), ("2026-12-04", 0));
        assert_eq!(b[1].day, "2026-12-05");
        assert_eq!(b[1].status, Status::Degraded);
        assert!((b[1].uptime - 100.0 * (86_400.0 - 600.0) / 86_400.0).abs() < 1e-9);
        // Today: 12h elapsed, bad = 10min + [1h, 3h] = 2h10m.
        assert_eq!(b[2].status, Status::Down);
        let want = 100.0 * (43_200.0 - 7_800.0) / 43_200.0;
        assert!((b[2].uptime - want).abs() < 1e-9, "{}", b[2].uptime);
        let want_all = 100.0 * ((86_400.0 - 600.0) + (43_200.0 - 7_800.0)) / (86_400.0 + 43_200.0);
        assert!((overall - want_all).abs() < 1e-9);
    }
}
