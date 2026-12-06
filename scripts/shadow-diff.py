#!/usr/bin/env python3
"""Compare a shadow aggregator with the live one before cutover.

One-shot (default): prints every component whose current status differs, then
per component the incidents each side archived over the last --days (or since
--since), and the ones that have no counterpart on the other side (starts
within --slack). A shadow restored from a dump also holds the live side's
older incidents, so pass --since with the time the shadow started:

    scripts/shadow-diff.py http://127.0.0.1:18361 http://127.0.0.1:18362 \
        --since "2026-12-06 14:11"

--watch SECS keeps sampling /api/status and appends one JSON line per sample
to --log (default shadow-diff.jsonl), then prints how long each component
disagreed, by which pair of statuses. Leave it running for the shadow week:

    scripts/shadow-diff.py LIVE SHADOW --watch 60 --log /var/tmp/shadow.jsonl
    scripts/shadow-diff.py LIVE SHADOW --summarize /var/tmp/shadow.jsonl

Only GETs public endpoints; safe against production.
"""

import argparse
import calendar
import collections
import json
import sys
import time
import urllib.request

CST = 8 * 3600


def get(base, path):
    req = urllib.request.Request(base.rstrip("/") + path, headers={"User-Agent": "bgs-shadow-diff"})
    with urllib.request.urlopen(req, timeout=20) as r:
        return json.load(r)


def statuses(base):
    o = get(base, "/api/status")
    return o["status"], {f'{c["domain"]}|{c["kind"]}': c["status"] for c in o["components"]}


def incidents(base, since):
    h = get(base, f"/api/incidents?from={since}&to={int(time.time()) + 3600}")
    out = collections.defaultdict(list)
    for i in h["incidents"]:
        if i["start_ts"] < since:  # the API returns overlapping ones too
            continue
        out[f'{i["domain"]}|{i["kind"]}'].append(i)
    for v in out.values():
        v.sort(key=lambda i: i["start_ts"])
    return out


def when(ts):
    return time.strftime("%m-%d %H:%M", time.gmtime(ts + CST))


def minutes(incs, now):
    return sum(max(60, (i.get("end_ts") or now) - i["start_ts"]) for i in incs) // 60


def unmatched(a, b, slack):
    starts = [i["start_ts"] for i in b]
    return [i for i in a if not any(abs(i["start_ts"] - s) <= slack for s in starts)]


def parse_since(v):
    """Unix seconds, or "YYYY-MM-DD HH:MM" in CST."""
    if v.isdigit():
        return int(v)
    return calendar.timegm(time.strptime(v, "%Y-%m-%d %H:%M")) - CST


def once(live, shadow, since, slack):
    now = int(time.time())
    (lo, ls), (so, ss) = statuses(live), statuses(shadow)
    print(f"overall: live={lo} shadow={so}")
    for k in sorted(set(ls) | set(ss)):
        if ls.get(k) != ss.get(k):
            print(f"  {k:<26} live={ls.get(k)} shadow={ss.get(k)}")

    li, si = incidents(live, since), incidents(shadow, since)
    print(f"\nincidents starting since {when(since)} CST (count / minutes):")
    print(f"  {'component':<26} {'live':>11} {'shadow':>11}")
    for k in sorted(set(li) | set(si)):
        a, b = li.get(k, []), si.get(k, [])
        print(f"  {k:<26} {len(a):>4} / {minutes(a, now):<5} {len(b):>4} / {minutes(b, now):<5}")
        for side, x, y in (("live only", a, b), ("shadow only", b, a)):
            for i in unmatched(x, y, slack):
                end = when(i["end_ts"]) if i.get("end_ts") else "ongoing"
                print(f"      {side:<12} {when(i['start_ts'])} → {end}  {i.get('status')}")


def watch(live, shadow, every, log):
    print(f"sampling every {every}s into {log}; Ctrl-C to stop", file=sys.stderr)
    while True:
        rec = {"ts": int(time.time())}
        try:
            rec["live"], rec["shadow"] = statuses(live)[1], statuses(shadow)[1]
        except Exception as e:  # keep sampling through restarts
            rec["error"] = str(e)
        with open(log, "a") as f:
            f.write(json.dumps(rec) + "\n")
        time.sleep(every)


def summarize(log):
    disagree = collections.Counter()
    samples, errors, prev = 0, 0, None
    for line in open(log):
        r = json.loads(line)
        if "error" in r:
            errors += 1
            prev = None
            continue
        samples += 1
        if prev is not None:
            dt = min(r["ts"] - prev, 300)  # don't count gaps as disagreement
            for k in set(r["live"]) | set(r["shadow"]):
                a, b = r["live"].get(k), r["shadow"].get(k)
                if a != b:
                    disagree[(k, a, b)] += dt
        prev = r["ts"]
    print(f"{samples} samples, {errors} errors")
    for (k, a, b), secs in disagree.most_common():
        print(f"  {k:<26} live={a!s:<9} shadow={b!s:<9} {secs // 60:>6} min")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("live")
    p.add_argument("shadow")
    p.add_argument("--days", type=int, default=7)
    p.add_argument("--since", type=parse_since, help='unix seconds or "YYYY-MM-DD HH:MM" CST; overrides --days')
    p.add_argument("--slack", type=int, default=180, help="seconds two incident starts may differ by")
    p.add_argument("--watch", type=int, metavar="SECS")
    p.add_argument("--log", default="shadow-diff.jsonl")
    p.add_argument("--summarize", metavar="LOG")
    a = p.parse_args()
    if a.summarize:
        summarize(a.summarize)
    elif a.watch:
        watch(a.live, a.shadow, a.watch, a.log)
    else:
        once(a.live, a.shadow, a.since or int(time.time()) - a.days * 86400, a.slack)


if __name__ == "__main__":
    main()
