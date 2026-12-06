package qq

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"strings"
	"time"
)

// oneBot implements SnowLuma's OneBot v11 HTTP API. Each backend owns an
// independent QQ state machine, so official and OneBot can run together.
type oneBot struct {
	http            *http.Client
	endpoint, token string
	groupID         int64
	bad, good       int
	alerted         bool
}

// NewOneBot shares the existing alert rules and message formatting. An empty
// endpoint disables it; groupID=0 allows health monitoring before QQ login.
func NewOneBot(endpoint, token string, groupID int64) *QQ {
	q := New("", "", "")
	if endpoint != "" && token != "" {
		q.onebot = &oneBot{http: &http.Client{Timeout: 10 * time.Second}, endpoint: strings.TrimRight(endpoint, "/"), token: token, groupID: groupID}
	}
	return q
}

func (b *oneBot) call(ctx context.Context, action string, body, result any) error {
	raw, err := json.Marshal(body)
	if err != nil {
		return err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, b.endpoint+"/"+action, bytes.NewReader(raw))
	if err != nil {
		return errors.New("onebot: invalid endpoint")
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Authorization", "Bearer "+b.token)
	resp, err := b.http.Do(req)
	if err != nil {
		// Avoid including endpoint credentials in logs or admin notices.
		return errors.New("onebot: HTTP request failed (check SSH tunnel and SnowLuma)")
	}
	defer resp.Body.Close()
	if resp.StatusCode/100 != 2 {
		return fmt.Errorf("onebot: HTTP %d", resp.StatusCode)
	}
	var envelope struct {
		Status  string          `json:"status"`
		RetCode *int            `json:"retcode"`
		Data    json.RawMessage `json:"data"`
	}
	if err := json.NewDecoder(io.LimitReader(resp.Body, 1<<20)).Decode(&envelope); err != nil {
		return errors.New("onebot: malformed response")
	}
	if envelope.RetCode == nil {
		return errors.New("onebot: missing retcode")
	}
	if *envelope.RetCode != 0 || envelope.Status != "ok" {
		return fmt.Errorf("onebot: API failed (status %q, retcode %d)", envelope.Status, *envelope.RetCode)
	}
	if result != nil {
		if err := json.Unmarshal(envelope.Data, result); err != nil {
			return errors.New("onebot: malformed data")
		}
	}
	return nil
}

type segment struct {
	Type string            `json:"type"`
	Data map[string]string `json:"data"`
}

func (b *oneBot) send(text, ref string) (string, bool) {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	message := []segment{}
	if ref != "" {
		message = append(message, segment{Type: "reply", Data: map[string]string{"id": ref}})
	}
	message = append(message, segment{Type: "text", Data: map[string]string{"text": text}})
	var result struct {
		MessageID json.Number `json:"message_id"`
	}
	err := b.call(ctx, "send_group_msg", map[string]any{"group_id": b.groupID, "message": message}, &result)
	if err != nil || result.MessageID == "" {
		slog.Warn("onebot send failed", "err", err)
		return "", false
	}
	// Do not retry sends: a timeout may follow successful delivery.
	return result.MessageID.String(), true
}

// CheckHealth is called serially by a separate periodic job, independently of
// rollups/sends. Both failures and recovery need two consecutive observations.
// Successful notices are deduplicated; failed notices retry on the next check.
func (q *QQ) CheckHealth(ctx context.Context, notify func(string) bool) {
	if q == nil || q.onebot == nil {
		return
	}
	b := q.onebot
	ctx, cancel := context.WithTimeout(ctx, 10*time.Second)
	defer cancel()
	var state struct {
		Online bool `json:"online"`
		Good   bool `json:"good"`
	}
	err := b.call(ctx, "get_status", map[string]any{}, &state)
	// SnowLuma can report online/good even when its QQ connection cannot fetch
	// contacts. Check the configured group as well before declaring it healthy.
	if err == nil && state.Online && state.Good && b.groupID > 0 {
		var group struct {
			GroupID int64 `json:"group_id"`
		}
		err = b.call(ctx, "get_group_info", map[string]any{"group_id": b.groupID, "no_cache": true}, &group)
		if err == nil && group.GroupID != b.groupID {
			err = errors.New("onebot: target group unavailable")
		}
	}
	if ctx.Err() != nil && errors.Is(ctx.Err(), context.Canceled) {
		return
	}
	if err != nil || !state.Online || !state.Good {
		b.good = 0
		b.bad = min(b.bad+1, confirmations)
		if b.bad < confirmations || b.alerted {
			return
		}
		reason := "QQ 账号离线或收发链路异常"
		if err != nil {
			reason = err.Error()
		}
		slog.Warn("onebot unhealthy", "reason", reason)
		b.alerted = notify("SnowLuma 告警：" + reason + "。QQ 群通知可能无法送达，请检查 QQ 登录和 SSH 隧道。")
		return
	}
	b.bad = 0
	b.good = min(b.good+1, confirmations)
	if b.alerted && b.good >= confirmations && notify("SnowLuma 已恢复：QQ 账号在线，收发链路正常。") {
		b.alerted = false
	}
}
