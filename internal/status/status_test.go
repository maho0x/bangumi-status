package status

import (
	"testing"

	"bangumi-status/internal/types"
)

func TestOutageSurvivesMissingCoverage(t *testing.T) {
	s := &Service{outages: map[types.ComponentKey]outage{}}
	key := types.ComponentKey{Domain: "bgm.tv", Kind: types.KindAuth}
	for _, step := range []struct {
		at   int64
		st   types.Status
		want outage
	}{
		{100, types.StatusNone, outage{}},
		{200, types.StatusDown, outage{200, types.StatusDown}},
		{300, types.StatusNone, outage{200, types.StatusDown}},
		{400, types.StatusDegraded, outage{200, types.StatusDown}},
		{500, types.StatusOK, outage{}},
	} {
		if got := s.trackOutage(key, step.st, step.at); got != step.want {
			t.Errorf("%s at %d: got %+v, want %+v", step.st, step.at, got, step.want)
		}
	}
}

func TestSavedSnapshotLosesQuorumWhenProbesExpire(t *testing.T) {
	out := &types.Overall{
		UpdatedAt: 1000,
		Status:    types.StatusOK,
		Components: []types.ComponentStatus{{
			Status: types.StatusOK, LastCheck: 1000,
			ProbeViews: []types.ProbeView{
				{Probe: "a", TS: 995, Status: types.StatusOK},
				{Probe: "b", TS: 1000, Status: types.StatusOK},
			},
		}},
	}

	if got := displaySnapshot(out, 1175); got.Status != types.StatusOK {
		t.Fatalf("status at the edge of the window is %q", got.Status)
	}
	got := displaySnapshot(out, 1176)
	if got.Status != types.StatusNone || got.Components[0].Status != types.StatusNone {
		t.Fatalf("snapshot with one remaining observation is %+v", got)
	}
	if out.Components[0].Status != types.StatusOK {
		t.Fatal("original shared snapshot changed")
	}
}
