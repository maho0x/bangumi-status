// Package qq announces outages and recoveries in a QQ group through the
// official QQ bot API or OneBot HTTP. It follows the Telegram notifier's rules, but QQ
// messages cannot be edited, so each Process cycle posts at most one outage
// message and one recovery message instead of merging into earlier ones.
package qq

import (
	"log/slog"
	"net/http"
	"sync"
	"time"

	"bangumi-status/internal/target"
	"bangumi-status/internal/types"
)

// confirmations is how many consecutive observations a transition needs
// before it is announced.
const confirmations = 2

type outage struct {
	domain    string
	status    types.Status
	startedAt time.Time
	group     *group // announcing message; nil when restored after a restart
}

// group is one outage message and the outages it still covers.
type group struct {
	ref      string // message ref for quoting; "" if the send failed
	openedAt time.Time
	entries  []*outage
}

func (g *group) hasDown() bool {
	for _, o := range g.entries {
		if o.status == types.StatusDown {
			return true
		}
	}
	return false
}

func (g *group) remove(target *outage) {
	out := g.entries[:0]
	for _, o := range g.entries {
		if o != target {
			out = append(out, o)
		}
	}
	g.entries = out
}

// recoveries collects one cycle's announced recoveries into one message.
type recoveries struct {
	domains     []string
	startedAt   time.Time
	recoveredAt time.Time
	maxDur      time.Duration
	ref         string
}

type pending struct {
	status    types.Status
	count     int
	lastCheck int64
}

// QQ posts transition events to one group. A nil or unconfigured QQ is a no-op.
type QQ struct {
	api    client
	onebot *oneBot

	mu      sync.Mutex
	last    map[string]types.Status // last-announced status per component
	pending map[string]pending      // transitions awaiting confirmation
	outages map[string]*outage      // active (non-recovered) outages
}

func New(appID, secret, groupOpenID string) *QQ {
	return &QQ{
		api:     client{http: &http.Client{Timeout: 10 * time.Second}, appID: appID, secret: secret, groupOpenID: groupOpenID},
		last:    map[string]types.Status{},
		pending: map[string]pending{},
		outages: map[string]*outage{},
	}
}

func (q *QQ) Enabled() bool {
	return q != nil && (q.onebot != nil && q.onebot.groupID > 0 || q.api.appID != "" && q.api.secret != "" && q.api.groupOpenID != "")
}

func (q *QQ) send(text, ref string) (string, bool) {
	if q.onebot != nil {
		return q.onebot.send(text, ref)
	}
	return q.api.send(text, ref)
}

// SendText posts a plain text message to the configured group.
func (q *QQ) SendText(text string) bool {
	if !q.Enabled() {
		return false
	}
	_, ok := q.send(text, "")
	return ok
}

// Process detects status transitions and announces confirmed ones. Only
// alertable components (see target.Alertable) produce messages, and a
// transition must be observed on `confirmations` consecutive calls first.
func (q *QQ) Process(comps []types.ComponentStatus) {
	if !q.Enabled() {
		return
	}
	now := time.Now()
	var opened *group
	rec := recoveries{recoveredAt: now}

	q.mu.Lock()
	for _, c := range comps {
		key := c.Domain + "|" + string(c.Kind)
		alertable := target.Alertable(c.Domain, c.Kind)
		if c.Status == types.StatusNone {
			delete(q.pending, key)
			if _, seen := q.last[key]; seen {
				continue
			}
			if !c.OutageStatus.IsIncident() {
				q.last[key] = types.StatusNone
				continue
			}
			// A restart can happen while an active outage has no coverage.
			c.Status = c.OutageStatus
		}
		announced, seen := q.last[key]
		if !seen {
			q.last[key] = c.Status
			// State is in memory, so a restart during an outage would forget it.
			// Restore it silently — no duplicate alert — but keep enough to
			// announce the recovery.
			if c.Status != types.StatusOK && alertable {
				started := now
				if c.Since > 0 && c.Since <= now.Unix() {
					started = time.Unix(c.Since, 0)
				}
				q.outages[key] = &outage{domain: c.Domain, status: c.Status, startedAt: started}
				slog.Info("qq: restored active outage", "component", key)
			}
			continue
		}
		if c.Status == announced {
			delete(q.pending, key)
			continue
		}
		p := q.pending[key]
		if p.status != c.Status {
			p = pending{status: c.Status}
		}
		if c.Status == types.StatusOK && p.count > 0 && c.LastCheck <= p.lastCheck {
			continue
		}
		p.lastCheck = c.LastCheck
		p.count++
		if p.count < confirmations {
			q.pending[key] = p
			continue
		}
		delete(q.pending, key)
		q.last[key] = c.Status
		if !alertable {
			continue
		}

		o, active := q.outages[key]
		switch {
		case c.Status != types.StatusOK && (!active || c.Status == types.StatusDown && o.status == types.StatusDegraded):
			// A new outage, or a degraded one escalating to down: either way
			// it is announced in this cycle's outage message.
			q.detach(o)
			if opened == nil {
				opened = &group{openedAt: now}
			}
			o = &outage{domain: c.Domain, status: c.Status, startedAt: now, group: opened}
			opened.entries = append(opened.entries, o)
			q.outages[key] = o
		case c.Status == types.StatusOK && active:
			// Recoveries of degraded-only outages stay silent, matching the
			// fact that "有点不对劲" posts never get a "活了" follow-up.
			silent := o.status == types.StatusDegraded && (o.group == nil || !o.group.hasDown())
			q.detach(o)
			delete(q.outages, key)
			if silent {
				slog.Info("qq: degraded recovery (silent)", "domain", c.Domain)
				continue
			}
			rec.domains = append(rec.domains, c.Domain)
			rec.maxDur = max(rec.maxDur, now.Sub(o.startedAt))
			if rec.startedAt.IsZero() || o.startedAt.Before(rec.startedAt) {
				rec.startedAt = o.startedAt
			}
			if rec.ref == "" && o.group != nil {
				rec.ref = o.group.ref
			}
		}
	}
	var outageText string
	if opened != nil {
		outageText = renderOutage(opened)
	}
	q.mu.Unlock()

	if opened != nil {
		if ref, ok := q.send(outageText, ""); ok {
			q.mu.Lock()
			opened.ref = ref
			q.mu.Unlock()
			slog.Info("qq: outage message sent", "ref", ref)
		}
	}
	if len(rec.domains) > 0 {
		if _, ok := q.send(renderRecovery(&rec), rec.ref); ok {
			slog.Info("qq: recovery message sent", "domains", rec.domains)
		}
	}
}

// detach removes o from its outage message. Caller holds q.mu.
func (q *QQ) detach(o *outage) {
	if o != nil && o.group != nil {
		o.group.remove(o)
	}
}
