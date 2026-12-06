// Package status assembles the public status snapshot. Live status is cheap and
// recomputed often; the 30-day strip and incident walk are expensive and
// cached coarsely; the last snapshot is persisted so a restart serves at once.
package status

import (
	"context"
	"encoding/json"
	"errors"
	"log/slog"
	"os"
	"path/filepath"
	"sync"
	"sync/atomic"
	"time"

	"bangumi-status/internal/cache"
	"bangumi-status/internal/rollup"
	"bangumi-status/internal/store"
	"bangumi-status/internal/target"
	"bangumi-status/internal/types"

	"golang.org/x/sync/errgroup"
	"golang.org/x/sync/singleflight"
)

// ErrWarming means no snapshot exists yet; one is being computed.
var ErrWarming = errors.New("status cache is warming up")

const (
	// staleAfter makes a read trigger a background refresh.
	staleAfter = 30 * time.Second
	// tick is the steady refresh heartbeat when no ingest arrives.
	tick = 20 * time.Second
	// debounce bounds how often ingest-driven refreshes run: probes ingest
	// every ~4s combined, and an outage makes them all report at once.
	debounce = 2 * time.Second
	// refreshTimeout bounds one snapshot computation.
	refreshTimeout = 3 * time.Minute
	// historyTTL is the most important knob for database load: the 30-day
	// strip and 14-day walk barely move between refreshes, and caching them
	// keeps load flat however many clients watch.
	historyTTL = 5 * time.Minute

	stripDays    = 30
	incidentDays = 14
	// backfillDays matches retention: everything checks can still hold.
	backfillDays = 35
	backfillKey  = "incidents_backfilled_v1"
)

type history struct {
	days      []types.DayBucket
	incidents []types.Incident
	uptime    float64
}

type snapshot struct {
	overall *types.Overall
	at      time.Time
}

type outage struct {
	since  int64
	status types.Status
}

type Service struct {
	store     *store.Store
	cachePath string
	// onUpdate runs after every fresh snapshot (and the restored one).
	onUpdate []func(*types.Overall)

	current atomic.Pointer[snapshot]
	sf      singleflight.Group
	refresh chan struct{}
	history *cache.Value[map[types.ComponentKey]history]

	// Unknown coverage preserves an unresolved outage and its last severity.
	outageMu sync.Mutex
	outages  map[types.ComponentKey]outage
}

func New(st *store.Store, cachePath string, onUpdate ...func(*types.Overall)) *Service {
	s := &Service{
		store:     st,
		cachePath: cachePath,
		onUpdate:  onUpdate,
		refresh:   make(chan struct{}, 1),
		outages:   map[types.ComponentKey]outage{},
	}
	s.history = cache.NewValue(historyTTL, s.computeHistories)
	s.load()
	return s
}

// Snapshot returns the latest snapshot without triggering a refresh.
func (s *Service) Snapshot() (*types.Overall, bool) {
	if c := s.current.Load(); c != nil {
		return displaySnapshot(c.overall, time.Now().Unix()), true
	}
	return nil, false
}

// Get returns the latest snapshot, kicking off a background refresh when it
// is stale. Readers never wait on the database.
func (s *Service) Get() (*types.Overall, error) {
	c := s.current.Load()
	if c == nil || time.Since(c.at) >= staleAfter {
		go s.Refresh()
	}
	if c == nil {
		return nil, ErrWarming
	}
	return displaySnapshot(c.overall, time.Now().Unix()), nil
}

// RequestRefresh asks Run to recompute soon. It never blocks: a pending
// request already covers this one.
func (s *Service) RequestRefresh() {
	select {
	case s.refresh <- struct{}{}:
	default:
	}
}

// Run keeps the snapshot fresh until ctx is done.
func (s *Service) Run(ctx context.Context) {
	s.Refresh()
	last := time.Now()
	t := time.NewTicker(tick)
	defer t.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-t.C:
		case <-s.refresh:
			if time.Since(last) < debounce {
				continue
			}
		}
		s.Refresh()
		last = time.Now()
	}
}

// Refresh recomputes the snapshot; concurrent calls share one computation.
func (s *Service) Refresh() {
	s.sf.Do("", func() (any, error) {
		ctx, cancel := context.WithTimeout(context.Background(), refreshTimeout)
		defer cancel()
		out, err := s.compute(ctx)
		if err != nil {
			slog.Error("status refresh failed", "err", err)
			return nil, err
		}
		s.current.Store(&snapshot{overall: out, at: time.Now()})
		s.save(out)
		for _, f := range s.onUpdate {
			f(out)
		}
		return nil, nil
	})
}

// trackOutage keeps the last confirmed outage until probes confirm recovery.
// Caller holds outageMu.
func (s *Service) trackOutage(key types.ComponentKey, st types.Status, now int64) outage {
	switch {
	case st == types.StatusOK:
		delete(s.outages, key)
	case st.IsIncident():
		o := s.outages[key]
		if o.since == 0 {
			o.since = now
		}
		o.status = types.Worst(o.status, st)
		s.outages[key] = o
	}
	return s.outages[key]
}

// Rollups is the cheap live-only view the notifier polls, without history.
func (s *Service) Rollups(ctx context.Context) ([]types.ComponentStatus, error) {
	comps, err := s.rollups(ctx, nil)
	if err != nil {
		return nil, err
	}
	for i, c := range comps {
		if c.Status == types.StatusOK {
			var last int64
			for _, v := range c.ProbeViews {
				if v.Status == types.StatusOK && v.Region != rollup.ExcludedRegion {
					last = max(last, v.TS)
				}
			}
			comps[i].LastCheck = last
		}
	}
	return comps, nil
}

func (s *Service) rollups(ctx context.Context, hist map[types.ComponentKey]history) ([]types.ComponentStatus, error) {
	comps := target.Components()
	// Read and apply observations in one order even when the notifier and
	// snapshot jobs run concurrently.
	s.outageMu.Lock()
	defer s.outageMu.Unlock()
	views, err := s.store.LatestPerProbe(ctx, comps)
	if err != nil {
		return nil, err
	}

	now := time.Now().Unix()
	out := make([]types.ComponentStatus, 0, len(comps))
	for _, c := range comps {
		v := views[c.Key()]
		st, last, active, bad := rollup.Live(v, now)
		o := s.trackOutage(c.Key(), st, now)
		h := hist[c.Key()]
		incidents := h.incidents
		if st.IsIncident() && hist != nil {
			incidents = rollup.MergeOngoing(incidents, o.since, now, o.status, bad, active)
			ongoing := incidents[len(incidents)-1]
			o = outage{since: ongoing.StartTS, status: ongoing.Status}
			s.outages[c.Key()] = o
		}
		out = append(out, types.ComponentStatus{
			Domain: c.Domain, Kind: c.Kind, Label: c.Label, Status: st, Uptime: h.uptime, Since: o.since,
			OutageStatus: o.status, Days: h.days, LastCheck: last, ProbeViews: v, Incidents: incidents,
		})
	}
	return out, nil
}

func (s *Service) compute(ctx context.Context) (*types.Overall, error) {
	hist, err := s.history.Get(ctx)
	if err != nil {
		return nil, err
	}
	probes, err := s.store.Probes(ctx)
	if err != nil {
		return nil, err
	}
	online, err := s.store.Points(ctx, store.Online, time.Now().Add(-24*time.Hour), 0)
	if err != nil {
		return nil, err
	}
	comps, err := s.rollups(ctx, hist)
	if err != nil {
		return nil, err
	}

	out := &types.Overall{UpdatedAt: time.Now().Unix(), Probes: probes, Online: online, Components: comps}
	summarize(out)
	return out, nil
}

func summarize(out *types.Overall) {
	out.Status = types.StatusNone
	if len(out.Components) > 0 {
		out.Status = types.StatusOK
		for _, c := range out.Components {
			out.Status = types.Worst(out.Status, c.Status)
		}
	}
	out.Message = out.Status.Message()
}

// displaySnapshot ages out saved results during a refresh failure or startup.
// The current snapshot is immutable and may be in use by other readers.
func displaySnapshot(out *types.Overall, now int64) *types.Overall {
	if now-out.UpdatedAt <= int64(tick/time.Second) {
		return out
	}
	aged := *out
	aged.Components = append([]types.ComponentStatus(nil), out.Components...)
	for i, c := range aged.Components {
		st, _, _, _ := rollup.Live(c.ProbeViews, now)
		if st == types.StatusNone {
			aged.Components[i].Status = st
		}
	}
	summarize(&aged)
	return &aged
}

// computeHistories builds every component's strip and incident walk, and
// mirrors the walk into the durable incident archive. Each query is scoped to
// one component so it rides the (domain, kind, ts) index; concurrency is
// capped well under the pool size so a refresh never starves ingest.
func (s *Service) computeHistories(ctx context.Context) (map[types.ComponentKey]history, error) {
	since := time.Now().AddDate(0, 0, -incidentDays)
	out := map[types.ComponentKey]history{}
	var mu sync.Mutex
	g, ctx := errgroup.WithContext(ctx)
	g.SetLimit(2)
	for _, c := range target.Components() {
		g.Go(func() error {
			days, err := s.store.DailyBuckets(ctx, c.Domain, c.Kind, stripDays)
			if err != nil {
				return err
			}
			incidents, err := s.store.Incidents(ctx, c.Domain, c.Kind, since)
			if err != nil {
				return err
			}
			rollup.Overlay(days, incidents)
			// The archive rides the walk we already paid for. Its failure must
			// not fail the status page.
			if err := s.store.SyncIncidents(ctx, c.Domain, c.Kind, since.Unix(), incidents); err != nil {
				slog.Error("sync incidents", "component", c.Label, "err", err)
			}
			var ok, total int
			for _, b := range days {
				total += b.Total
				ok += b.Total - b.Down - b.Degrade
			}
			h := history{days: days, incidents: incidents}
			if total > 0 {
				h.uptime = float64(ok) / float64(total) * 100
			}
			mu.Lock()
			out[c.Key()] = h
			mu.Unlock()
			return nil
		})
	}
	return out, g.Wait()
}

// Backfill seeds the incident archive, once ever, from whatever raw checks
// retention still holds. It walks components serially so it never competes
// with ingest; if interrupted it leaves the marker unset and retries next boot.
func (s *Service) Backfill(ctx context.Context) {
	if _, done, err := s.store.GetConfig(ctx, backfillKey); err != nil || done {
		if err != nil {
			slog.Error("incident backfill: read marker", "err", err)
		}
		return
	}
	since := time.Now().AddDate(0, 0, -backfillDays)
	total := 0
	for _, c := range target.Components() {
		incs, err := s.store.Incidents(ctx, c.Domain, c.Kind, since)
		if err == nil {
			err = s.store.SyncIncidents(ctx, c.Domain, c.Kind, since.Unix(), incs)
		}
		if err != nil {
			slog.Error("incident backfill", "component", c.Label, "err", err)
			return
		}
		total += len(incs)
	}
	if err := s.store.SetConfig(ctx, backfillKey, time.Now().UTC().Format(time.RFC3339)); err != nil {
		slog.Error("incident backfill: write marker", "err", err)
		return
	}
	slog.Info("incident backfill done", "incidents", total, "days", backfillDays)
}

// load restores the persisted snapshot, marked stale so the first read
// refreshes it, together with each component's outage start.
func (s *Service) load() {
	if s.cachePath == "" {
		return
	}
	body, err := os.ReadFile(s.cachePath)
	if err != nil {
		if !errors.Is(err, os.ErrNotExist) {
			slog.Warn("status cache load", "err", err)
		}
		return
	}
	var o types.Overall
	if err := json.Unmarshal(body, &o); err != nil {
		slog.Warn("status cache load", "err", err)
		return
	}
	// Drop retired components and restore unresolved outages, including those
	// with unknown coverage. Older caches recorded severity in Status alone.
	kept := o.Components[:0]
	for _, c := range o.Components {
		key := types.ComponentKey{Domain: c.Domain, Kind: c.Kind}
		if !target.Monitored(c.Domain, c.Kind) {
			continue
		}
		severity := c.OutageStatus
		if !severity.IsIncident() {
			severity = c.Status
		}
		if severity.IsIncident() && c.Since != 0 {
			s.outages[key] = outage{since: c.Since, status: severity}
			c.OutageStatus = severity
		}
		c.Status, _, _, _ = rollup.Live(c.ProbeViews, time.Now().Unix())
		kept = append(kept, c)
	}
	o.Components = kept
	summarize(&o)
	s.current.Store(&snapshot{overall: &o, at: time.Now().Add(-staleAfter - time.Second)})
	for _, f := range s.onUpdate {
		f(&o)
	}
	slog.Info("loaded status cache", "path", s.cachePath)
}

// save persists the snapshot atomically (write + rename).
func (s *Service) save(o *types.Overall) {
	if s.cachePath == "" {
		return
	}
	err := func() error {
		body, err := json.Marshal(o)
		if err != nil {
			return err
		}
		if err := os.MkdirAll(filepath.Dir(s.cachePath), 0o755); err != nil {
			return err
		}
		tmp := s.cachePath + ".tmp"
		if err := os.WriteFile(tmp, body, 0o644); err != nil {
			return err
		}
		return os.Rename(tmp, s.cachePath)
	}()
	if err != nil {
		slog.Warn("status cache save", "err", err)
	}
}
