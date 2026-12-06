package qq

import (
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"net/http"
	"os"
	"regexp"
	"strings"
	"testing"
	"time"

	"bangumi-status/internal/types"
)

var update = flag.Bool("update", false, "rewrite golden files")

type rtFunc func(*http.Request) (*http.Response, error)

func (f rtFunc) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }

var (
	reDur   = regexp.MustCompile(`\d+ (小时|分|秒)( \d+ (分|秒))*`)
	reClock = regexp.MustCompile(`(\d{2}-\d{2} )?\d{2}:\d{2}(:\d{2})?`)
)

func norm(s string) string {
	s = reDur.ReplaceAllString(s, "DUR")
	return reClock.ReplaceAllString(s, "T")
}

// harness wires a QQ to a fake open platform and records every call.
type harness struct {
	lastCheck int64
	q         *QQ
	log       []string
	tokens    int
	sent      int
	expiresIn string
	failSend  bool // every message send fails
	rejectRef bool // sends quoting a message fail
	deny      int  // the next N message sends answer 401
}

func newHarness() *harness {
	h := &harness{expiresIn: "7200"}
	h.q = New("APPID", "SECRET", "GROUP")
	h.q.api.http.Transport = rtFunc(func(r *http.Request) (*http.Response, error) {
		body, _ := io.ReadAll(r.Body)
		status, resp := http.StatusOK, ""
		if r.URL.Path == "/app/getAppAccessToken" {
			var req map[string]string
			_ = json.Unmarshal(body, &req)
			h.tokens++
			h.log = append(h.log, fmt.Sprintf("token appId=%s clientSecret=%s", req["appId"], req["clientSecret"]))
			resp = fmt.Sprintf(`{"access_token":"T%d","expires_in":%q}`, h.tokens, h.expiresIn)
		} else {
			var req struct {
				MsgType int    `json:"msg_type"`
				Content string `json:"content"`
				Ref     *struct {
					MessageID string `json:"message_id"`
				} `json:"message_reference"`
			}
			_ = json.Unmarshal(body, &req)
			line := fmt.Sprintf("%s %s [%s] msg_type=%d", r.Method, r.URL.Path, r.Header.Get("Authorization"), req.MsgType)
			if req.Ref != nil {
				line += " ref=" + req.Ref.MessageID
			}
			h.log = append(h.log, line+"\n"+norm(req.Content))
			switch {
			case h.deny > 0:
				h.deny--
				status, resp = http.StatusUnauthorized, `{"err_code":11243,"message":"token invalid","trace_id":"t"}`
			case h.failSend:
				status, resp = http.StatusInternalServerError, `{"err_code":50055001,"message":"消息发送异常，请稍后重试","trace_id":"t"}`
			case h.rejectRef && req.Ref != nil:
				status, resp = http.StatusBadRequest, `{"err_code":40034024,"message":"请求参数msg_id无效或越权","trace_id":"t"}`
			default:
				h.sent++
				resp = fmt.Sprintf(`{"id":"ROBOT1.0_%d","timestamp":"2026-07-21T10:00:00+08:00","ext_info":{"ref_idx":"REFIDX_%d"}}`, h.sent, h.sent)
			}
		}
		return &http.Response{StatusCode: status, Body: io.NopCloser(strings.NewReader(resp)), Header: http.Header{}}, nil
	})
	return h
}

// tick feeds one Process call. spec is "domain|kind=status[@sinceAgo]" items.
func (h *harness) tick(spec ...string) {
	h.lastCheck++
	var comps []types.ComponentStatus
	for _, s := range spec {
		kv := strings.SplitN(s, "=", 2)
		dk := strings.SplitN(kv[0], "|", 2)
		st, since := kv[1], int64(0)
		if i := strings.IndexByte(st, '@'); i >= 0 {
			var ago int64
			fmt.Sscan(st[i+1:], &ago)
			since = time.Now().Unix() - ago
			st = st[:i]
		}
		comps = append(comps, types.ComponentStatus{Domain: dk[0], Kind: types.Kind(dk[1]), Status: types.Status(st), Since: since, LastCheck: h.lastCheck})
	}
	h.q.Process(comps)
}

const (
	bgm   = "bgm.tv|auth"
	bgt   = "bangumi.tv|auth"
	guest = "bgm.tv|guest"
	api   = "api.bgm.tv|auth"
	next  = "next.bgm.tv/p1|auth"
)

func TestQQGolden(t *testing.T) {
	out := map[string][]string{}
	run := func(name string, f func(h *harness)) {
		h := newHarness()
		f(h)
		out[name] = h.log
	}
	all := func(st map[string]string) []string {
		var s []string
		for _, k := range []string{bgm, bgt, guest, api, next} {
			v := "ok"
			if x, ok := st[k]; ok {
				v = x
			}
			s = append(s, k+"="+v)
		}
		return s
	}
	both := map[string]string{bgm: "down", bgt: "down"}

	run("same-cycle-batch", func(h *harness) {
		h.tick(all(nil)...)
		h.tick(all(both)...)
		h.tick(all(both)...)
		h.tick(all(nil)...)
		h.tick(all(nil)...)
	})
	run("cross-cycle-no-merge", func(h *harness) {
		h.tick(all(nil)...)
		h.tick(all(map[string]string{bgm: "down"})...)
		h.tick(all(map[string]string{bgm: "down"})...)
		h.tick(all(both)...)
		h.tick(all(both)...)
		h.tick(all(nil)...)
		h.tick(all(nil)...)
	})
	run("staggered-recovery", func(h *harness) {
		h.tick(all(nil)...)
		h.tick(all(both)...)
		h.tick(all(both)...)
		h.tick(all(map[string]string{bgt: "down"})...)
		h.tick(all(map[string]string{bgt: "down"})...)
		h.tick(all(nil)...)
		h.tick(all(nil)...)
	})
	run("degraded-then-down-then-recover", func(h *harness) {
		h.tick(all(nil)...)
		h.tick(all(map[string]string{bgm: "degraded"})...)
		h.tick(all(map[string]string{bgm: "degraded"})...)
		h.tick(all(map[string]string{bgm: "down"})...)
		h.tick(all(map[string]string{bgm: "down"})...)
		h.tick(all(nil)...)
		h.tick(all(nil)...)
	})
	run("degraded-silent-recovery", func(h *harness) {
		h.tick(all(nil)...)
		h.tick(all(map[string]string{bgt: "degraded"})...)
		h.tick(all(map[string]string{bgt: "degraded"})...)
		h.tick(all(nil)...)
		h.tick(all(nil)...)
	})
	// A degraded entry sharing a message with a down one is announced on
	// recovery while the down one is still in the message, silent after.
	run("mixed-group", func(h *harness) {
		mixed := map[string]string{bgm: "down", bgt: "degraded"}
		h.tick(all(nil)...)
		h.tick(all(mixed)...)
		h.tick(all(mixed)...)
		h.tick(all(map[string]string{bgm: "down"})...)
		h.tick(all(map[string]string{bgm: "down"})...)
		h.tick(all(nil)...)
		h.tick(all(nil)...)
	})
	run("mixed-group-down-recovers-first", func(h *harness) {
		mixed := map[string]string{bgm: "down", bgt: "degraded"}
		h.tick(all(nil)...)
		h.tick(all(mixed)...)
		h.tick(all(mixed)...)
		h.tick(all(map[string]string{bgt: "degraded"})...)
		h.tick(all(map[string]string{bgt: "degraded"})...)
		h.tick(all(nil)...)
		h.tick(all(nil)...)
	})
	run("restart-restore", func(h *harness) {
		h.tick(all(map[string]string{bgm: "down@600", bgt: "degraded@300"})...)
		h.tick(all(map[string]string{bgm: "down@600", bgt: "degraded@300"})...)
		h.tick(all(nil)...)
		h.tick(all(nil)...)
	})
	run("non-alertable", func(h *harness) {
		h.tick(all(nil)...)
		for i := 0; i < 3; i++ {
			h.tick(all(map[string]string{guest: "down", api: "down", next: "down"})...)
		}
		h.tick(all(nil)...)
		h.tick(all(nil)...)
	})
	run("flapping", func(h *harness) {
		h.tick(all(nil)...)
		h.tick(all(map[string]string{bgm: "down"})...)
		h.tick(all(nil)...)
		h.tick(all(map[string]string{bgm: "degraded"})...)
		h.tick(all(map[string]string{bgm: "down"})...)
		h.tick(all(nil)...)
	})
	run("send-failure", func(h *harness) {
		h.tick(all(nil)...)
		h.failSend = true
		h.tick(all(map[string]string{bgm: "down"})...)
		h.tick(all(map[string]string{bgm: "down"})...)
		h.failSend = false
		h.tick(all(nil)...)
		h.tick(all(nil)...)
	})
	run("reference-rejected", func(h *harness) {
		h.rejectRef = true
		h.tick(all(nil)...)
		h.tick(all(map[string]string{bgm: "down"})...)
		h.tick(all(map[string]string{bgm: "down"})...)
		h.tick(all(nil)...)
		h.tick(all(nil)...)
	})
	run("token-expiring", func(h *harness) {
		h.expiresIn = "30"
		h.tick(all(nil)...)
		h.tick(all(map[string]string{bgm: "down"})...)
		h.tick(all(map[string]string{bgm: "down"})...)
		h.tick(all(nil)...)
		h.tick(all(nil)...)
	})
	run("token-revoked", func(h *harness) {
		h.tick(all(nil)...)
		h.tick(all(map[string]string{bgm: "down"})...)
		h.deny = 1
		h.tick(all(map[string]string{bgm: "down"})...)
		h.tick(all(nil)...)
		h.deny = 1
		h.tick(all(nil)...)
	})
	run("disabled", func(h *harness) {
		h.q.api.groupOpenID = ""
		h.tick(all(nil)...)
		h.tick(all(both)...)
		h.tick(all(both)...)
	})

	got, _ := json.MarshalIndent(out, "", " ")
	const path = "testdata/qq_golden.json"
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

func TestMissingCoverageInterruptsRecoveryDebounce(t *testing.T) {
	h := newHarness()
	h.tick(bgm + "=ok")
	h.tick(bgm + "=down")
	h.tick(bgm + "=down")
	outageCalls := len(h.log)
	h.tick(bgm + "=ok")
	h.tick(bgm + "=none")
	h.tick(bgm + "=none")
	h.tick(bgm + "=ok")
	if len(h.log) != outageCalls {
		t.Fatalf("missing coverage or a single healthy observation sent a notice: %v", h.log)
	}
	h.tick(bgm + "=ok")
	if len(h.log) != outageCalls+1 || !strings.Contains(h.log[outageCalls], "活了") {
		t.Fatalf("two healthy observations should send one recovery: %v", h.log)
	}
}

func TestARecoveryNeedsAnUpdatedCheck(t *testing.T) {
	h := newHarness()
	h.tick(bgm + "=ok")
	h.tick(bgm + "=down")
	h.tick(bgm + "=down")
	outageCalls := len(h.log)
	h.tick(bgm + "=ok")
	h.lastCheck--
	h.tick(bgm + "=ok")
	if len(h.log) != outageCalls {
		t.Fatalf("repeated healthy snapshot sent a recovery: %v", h.log)
	}
	h.tick(bgm + "=ok")
	if len(h.log) != outageCalls+1 || !strings.Contains(h.log[outageCalls], "活了") {
		t.Fatalf("fresh healthy check should send one recovery: %v", h.log)
	}
}
