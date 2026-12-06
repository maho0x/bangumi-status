package qq

import (
	"fmt"
	"strings"
	"time"

	"bangumi-status/internal/types"
)

// displayDomain swaps "." for a full-width "．": the platform refuses
// messages containing URLs outside the bot's ICP-registered whitelist, and a
// bare "bgm.tv" reads as one.
func displayDomain(d string) string { return strings.ReplaceAll(d, ".", "．") }

func renderOutage(g *group) string {
	down := g.hasDown()
	var b strings.Builder
	if down {
		b.WriteString("Bangumi 可能Boom了\n")
	} else {
		b.WriteString("Bangumi 有点不对劲\n")
	}
	fmt.Fprintf(&b, "在 %s\n", fmtMoment(g.openedAt, g.openedAt))
	for _, o := range g.entries {
		if o.status == types.StatusDown {
			fmt.Fprintf(&b, "🔴 %s 中断\n", displayDomain(o.domain))
		} else {
			fmt.Fprintf(&b, "🟡 %s 响应异常\n", displayDomain(o.domain))
		}
	}
	if down {
		b.WriteString("#炸了")
	} else {
		b.WriteString("#降级")
	}
	return b.String()
}

func renderRecovery(r *recoveries) string {
	domains := make([]string, len(r.domains))
	for i, d := range r.domains {
		domains[i] = displayDomain(d)
	}
	return fmt.Sprintf("Bangumi 活了！\n开始于 %s\n恢复于 %s\n%s 恢复正常，这次大概炸了 %s。\n#活了",
		fmtMoment(r.startedAt, r.recoveredAt), fmtMoment(r.recoveredAt, r.startedAt),
		strings.Join(domains, "、"), fmtApproxDuration(r.maxDur))
}

// fmtMoment formats t as a Beijing wall-clock time, adding the date only when
// it falls on a different day than ref.
func fmtMoment(t, ref time.Time) string {
	if t.IsZero() {
		t = time.Now()
	}
	if ref.IsZero() {
		ref = time.Now()
	}
	bt, br := t.In(types.CST), ref.In(types.CST)
	if bt.Year() == br.Year() && bt.YearDay() == br.YearDay() {
		return bt.Format(time.TimeOnly)
	}
	return bt.Format("01-02 15:04:05")
}

func fmtApproxDuration(d time.Duration) string {
	total := max(int(d.Round(time.Second)/time.Second), 1)
	h, m, s := total/3600, total%3600/60, total%60
	var parts []string
	if h > 0 {
		parts = append(parts, fmt.Sprintf("%d 小时", h))
	}
	if m > 0 {
		parts = append(parts, fmt.Sprintf("%d 分", m))
	}
	if s > 0 || len(parts) == 0 {
		parts = append(parts, fmt.Sprintf("%d 秒", s))
	}
	return strings.Join(parts, " ")
}
