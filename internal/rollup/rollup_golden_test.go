package rollup

import (
	"bangumi-status/internal/types"
	"encoding/json"
	"flag"
	"fmt"
	"math/rand"
	"os"
	"testing"
	"time"
)

var update = flag.Bool("update", false, "rewrite golden files")

func TestRollupGolden(t *testing.T) {
	out := map[string]any{}

	var quorums []int
	for n := 0; n <= 12; n++ {
		quorums = append(quorums, Quorum(n))
	}
	out["quorum"] = quorums

	// Incident walks over deterministic pseudo-random event streams.
	statuses := []types.Status{types.StatusOK, types.StatusOK, types.StatusOK, types.StatusDegraded, types.StatusDown}
	var walks [][]types.Incident
	for seed := int64(1); seed <= 12; seed++ {
		rng := rand.New(rand.NewSource(seed))
		nProbes := 2 + rng.Intn(6)
		acc := NewWalker()
		ts := int64(1_700_000_000)
		// Regime switches make long outages likely instead of pure noise.
		bias := 0
		for i := 0; i < 600; i++ {
			if rng.Intn(40) == 0 {
				bias = rng.Intn(3)
			}
			ts += int64(rng.Intn(25))
			if rng.Intn(80) == 0 {
				ts += 400 // gap longer than the staleness window
			}
			probe := fmt.Sprintf("p%d", rng.Intn(nProbes))
			st := statuses[rng.Intn(len(statuses))]
			if bias == 1 && rng.Intn(3) > 0 {
				st = types.StatusDown
			} else if bias == 2 && rng.Intn(3) > 0 {
				st = types.StatusDegraded
			}
			acc.Add(ts, probe, st)
		}
		walks = append(walks, acc.Finish())
	}
	out["walks"] = walks

	// Live rollup: relative timestamps, cn excluded, stale probes ignored.
	now := time.Now().Unix()
	views := func(spec ...any) []types.ProbeView {
		var vs []types.ProbeView
		for i := 0; i < len(spec); i += 3 {
			vs = append(vs, types.ProbeView{Probe: fmt.Sprint("p", i), Region: spec[i].(string), Status: spec[i+1].(types.Status), TS: now - int64(spec[i+2].(int))})
		}
		return vs
	}
	ok, deg, down := types.StatusOK, types.StatusDegraded, types.StatusDown
	type liveOut struct {
		Status     types.Status
		LastAgo    int64
		Active, Bd int
	}
	var live []liveOut
	for _, vs := range [][]types.ProbeView{
		nil,
		views("jp", down, 5, "jp", down, 10, "sg", ok, 3),
		views("jp", down, 5, "cn", down, 1, "sg", ok, 3),
		views("jp", down, 5, "hk", deg, 10, "sg", ok, 3),
		views("jp", down, 5, "hk", down, 500, "sg", ok, 3),
		views("jp", down, 5, "hk", down, 5, "sg", down, 3, "us", ok, 1),
		views("jp", deg, 5, "hk", deg, 5, "sg", ok, 3, "us", ok, 1),
		views("cn", down, 1),
	} {
		st, last, a, b := Live(vs, now)
		ago := int64(-1)
		if last > 0 {
			ago = now - last
		}
		live = append(live, liveOut{st, ago, a, b})
	}
	out["live"] = live

	walk := []types.Incident{
		{StartTS: 100, EndTS: 200, Status: deg, PeakDown: 2, PeakTotal: 5},
		{StartTS: 900, EndTS: 1000, Status: down, PeakDown: 4, PeakTotal: 5},
		{StartTS: 1100, EndTS: 1150, Status: deg, PeakDown: 3, PeakTotal: 5},
	}
	out["merge"] = [][]types.Incident{
		MergeOngoing(walk, 950, 1300, deg, 2, 5),
		MergeOngoing(walk, 1200, 1210, down, 5, 6),
		MergeOngoing(nil, 10, 20, deg, 1, 3),
	}

	start := time.Date(2026, 3, 1, 0, 0, 0, 0, types.CST)
	buckets := []types.DayBucket{
		{Day: "2026-03-01", Uptime: 95, Total: 100, Down: 3, Degrade: 2, Status: types.StatusDown},
		{Day: "2026-03-02", Uptime: 95, Total: 100, Degrade: 5, Status: types.StatusDegraded},
		{Day: "2026-03-03"},
		{Day: "2026-03-04", Uptime: 100, Total: 50, Status: types.StatusOK},
		{Day: "2026-03-05"},
	}
	Overlay(buckets, []types.Incident{
		{StartTS: start.AddDate(0, 0, 1).Add(23 * time.Hour).Unix(), EndTS: start.AddDate(0, 0, 3).Add(time.Hour).Unix(), Status: down},
		{StartTS: start.AddDate(0, 0, 4).Unix(), EndTS: start.AddDate(0, 0, 4).Unix() + 60, Status: deg},
		{StartTS: start.AddDate(0, 0, -3).Unix(), EndTS: start.AddDate(0, 0, -2).Unix(), Status: down},
	})
	out["buckets"] = buckets

	got, _ := json.MarshalIndent(out, "", " ")
	const path = "testdata/rollup_golden.json"
	if *update {
		if err := os.WriteFile(path, got, 0o644); err != nil {
			t.Fatal(err)
		}
		return
	}
	want, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if string(want) != string(got) {
		t.Fatalf("golden mismatch against %s; got:\n%s", path, got)
	}
}

func TestLiveRequiresFreshConclusiveQuorum(t *testing.T) {
	const now = 1000
	views := []types.ProbeView{
		{Probe: "a", TS: now, Status: types.StatusOK},
		{Probe: "b", TS: now, Status: types.StatusNone},
		{Probe: "c", TS: now - StaleAfter - 1, Status: types.StatusOK},
		{Probe: "d", Region: ExcludedRegion, TS: now, Status: types.StatusOK},
	}
	if st, last, active, bad := Live(views, now); st != types.StatusNone || last != now || active != 2 || bad != 0 {
		t.Fatalf("inconclusive votes yielded %q last=%d active=%d bad=%d", st, last, active, bad)
	}
	views[1].Status = types.StatusOK
	if st, _, _, _ := Live(views, now); st != types.StatusOK {
		t.Errorf("two fresh normal votes yielded %q", st)
	}
	views[0].Status, views[1].Status = types.StatusDown, types.StatusDown
	if st, _, _, _ := Live(views, now); st != types.StatusDown {
		t.Errorf("two fresh outage votes yielded %q", st)
	}
}

func TestWalkerKeepsAnOutageOpenAcrossMissingCoverage(t *testing.T) {
	w := NewWalker()
	w.Add(1000, "a", types.StatusDown)
	w.Add(1001, "b", types.StatusDown)
	w.Add(1200, "a", types.StatusNone)
	w.Add(1210, "b", types.StatusNone)
	w.Add(2000, "a", types.StatusDown)
	w.Add(2001, "b", types.StatusDown)
	w.Add(2100, "a", types.StatusOK)
	w.Add(2101, "b", types.StatusOK)
	w.Add(2200, "a", types.StatusDown)
	w.Add(2201, "b", types.StatusDown)

	incs := w.Finish()
	if len(incs) != 2 || incs[0].StartTS != 1001 || incs[0].EndTS != 2001 || incs[1].StartTS != 2201 {
		t.Fatalf("want one outage across missing coverage and a new outage after healthy quorum, got %+v", incs)
	}

	merged := MergeOngoing(incs[:1], 2000, 2050, types.StatusDown, 2, 2)
	if len(merged) != 1 || merged[0].StartTS != 1001 || merged[0].DurationS != 1049 {
		t.Fatalf("want the ongoing incident to keep the confirmed original start, got %+v", merged)
	}
}
