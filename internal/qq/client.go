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
	"net/url"
	"sync"
	"time"
)

const (
	apiBase  = "https://api.bot.qq.com"
	tokenURL = apiBase + "/app/getAppAccessToken"
	// tokenMargin renews the access token this long before it expires; the
	// platform only issues a new one inside the old one's last minute.
	tokenMargin = time.Minute
)

// client is a minimal QQ open platform client that posts to one group.
type client struct {
	http        *http.Client
	appID       string
	secret      string
	groupOpenID string

	mu      sync.Mutex
	token   string
	expires time.Time
}

// apiError is an open platform failure response. Failures can arrive with
// HTTP 200, so the body codes count as much as the status.
type apiError struct {
	Status  int    `json:"-"`
	ErrCode int    `json:"err_code"`
	Code    int    `json:"code"`
	Message string `json:"message"`
	TraceID string `json:"trace_id"`
}

func (e *apiError) Error() string {
	return fmt.Sprintf("http %d, code %d: %s (trace %s)", e.Status, max(e.ErrCode, e.Code), e.Message, e.TraceID)
}

// post sends body as JSON and decodes a successful response into result (may be nil).
func (c *client) post(ctx context.Context, endpoint, token string, body, result any) error {
	b, err := json.Marshal(body)
	if err != nil {
		return err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, endpoint, bytes.NewReader(b))
	if err != nil {
		return err
	}
	req.Header.Set("Content-Type", "application/json")
	if token != "" {
		req.Header.Set("Authorization", "QQBot "+token)
	}
	resp, err := c.http.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	raw, err := io.ReadAll(io.LimitReader(resp.Body, 1<<20))
	if err != nil {
		return err
	}
	var e apiError
	_ = json.Unmarshal(raw, &e)
	if resp.StatusCode/100 != 2 || e.ErrCode != 0 || e.Code != 0 {
		e.Status = resp.StatusCode
		if e.Message == "" {
			e.Message = string(raw[:min(len(raw), 200)])
		}
		return &e
	}
	if result != nil {
		return json.Unmarshal(raw, result)
	}
	return nil
}

// accessToken returns a cached access token, renewing it near expiry.
func (c *client) accessToken(ctx context.Context) (string, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.token != "" && time.Until(c.expires) > tokenMargin {
		return c.token, nil
	}
	var r struct {
		AccessToken string      `json:"access_token"`
		ExpiresIn   json.Number `json:"expires_in"` // documented as a number, served as a string
	}
	if err := c.post(ctx, tokenURL, "", map[string]string{"appId": c.appID, "clientSecret": c.secret}, &r); err != nil {
		return "", fmt.Errorf("access token: %w", err)
	}
	secs, err := r.ExpiresIn.Int64()
	if err != nil || r.AccessToken == "" {
		return "", errors.New("access token: malformed response")
	}
	c.token, c.expires = r.AccessToken, time.Now().Add(time.Duration(secs)*time.Second)
	return c.token, nil
}

func (c *client) dropToken() {
	c.mu.Lock()
	c.token = ""
	c.mu.Unlock()
}

// send posts text to the group, quoting the message ref when set, and returns
// the new message's ref for later quoting. A 401 is retried once with a fresh
// token, and a rejected quoted message is resent unquoted, so neither a
// revoked token nor a stale reference costs an alert. Transport errors are
// not retried, since the message may have gone out anyway.
func (c *client) send(text, ref string) (string, bool) {
	id, err := c.sendOnce(text, ref)
	var apiErr *apiError
	if errors.As(err, &apiErr) {
		switch {
		case apiErr.Status == http.StatusUnauthorized: // sendOnce dropped the token
			id, err = c.sendOnce(text, ref)
		case ref != "":
			slog.Warn("qq send with reference failed, retrying without", "err", err)
			id, err = c.sendOnce(text, "")
		}
	}
	if err != nil {
		slog.Warn("qq send failed", "err", err)
		return "", false
	}
	return id, true
}

func (c *client) sendOnce(text, ref string) (string, error) {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	token, err := c.accessToken(ctx)
	if err != nil {
		return "", err
	}
	body := map[string]any{"msg_type": 0, "content": text}
	if ref != "" {
		body["message_reference"] = map[string]string{"message_id": ref}
	}
	var r struct {
		ExtInfo struct {
			RefIdx string `json:"ref_idx"`
		} `json:"ext_info"`
	}
	err = c.post(ctx, apiBase+"/v2/groups/"+url.PathEscape(c.groupOpenID)+"/messages", token, body, &r)
	var apiErr *apiError
	if errors.As(err, &apiErr) && apiErr.Status == http.StatusUnauthorized {
		c.dropToken()
	}
	return r.ExtInfo.RefIdx, err
}
