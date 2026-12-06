package wikitopics

import (
	"context"
	"io"
	"net/http"
	"strings"
	"testing"
)

type rtFunc func(*http.Request) (*http.Response, error)

func (f rtFunc) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }

type memStore struct {
	vals map[string]string
}

func (m *memStore) GetConfig(_ context.Context, key string) (string, bool, error) {
	v, ok := m.vals[key]
	return v, ok, nil
}

func (m *memStore) SetConfig(_ context.Context, key, value string) error {
	if m.vals == nil {
		m.vals = map[string]string{}
	}
	m.vals[key] = value
	return nil
}

func TestWatcherPoll(t *testing.T) {
	var body string
	client := &http.Client{Transport: rtFunc(func(r *http.Request) (*http.Response, error) {
		return &http.Response{
			StatusCode: http.StatusOK,
			Body:       io.NopCloser(strings.NewReader(body)),
			Header:     http.Header{},
		}, nil
	})}
	store := &memStore{}
	var sent []string
	failSend := false

	w := &Watcher{
		URL:       "https://next.bgm.tv/p1/groups/wiki/topics?limit=20",
		UserAgent: "test-agent",
		Client:    client,
		Store:     store,
		Send: func(text string) bool {
			if failSend {
				return false
			}
			sent = append(sent, text)
			return true
		},
	}

	// First poll seeds the highest ID without sending anything.
	body = `{"data":[
		{"id":474082,"title":"协力楼","creator":{"username":"u1","nickname":"特莉丝塔"}},
		{"id":463691,"title":"旧置顶","creator":{"username":"u2","nickname":"咸鱼"}}
	]}`
	if err := w.Poll(context.Background()); err != nil {
		t.Fatalf("first poll: %v", err)
	}
	if len(sent) != 0 {
		t.Fatalf("first poll should not send, got %v", sent)
	}
	if got := store.vals[configKey]; got != "474082" {
		t.Fatalf("seeded watermark = %q, want 474082", got)
	}

	// Bumped older topic is ignored; two new topics are sent in ascending ID order.
	body = `{"data":[
		{"id":463691,"title":"旧置顶被回复顶上来了","creator":{"username":"u2","nickname":"咸鱼"}},
		{"id":474090,"title":"新帖二","creator":{"username":"alice","nickname":""}},
		{"id":474085,"title":"新帖一","creator":{"username":"bob","nickname":"鲍勃"}}
	]}`
	if err := w.Poll(context.Background()); err != nil {
		t.Fatalf("second poll: %v", err)
	}
	if len(sent) != 2 {
		t.Fatalf("sent %d messages, want 2: %v", len(sent), sent)
	}
	want1 := "维基小组新帖\n新帖一\n发帖人：鲍勃\nhttps://bgm.tv/group/topic/474085"
	want2 := "维基小组新帖\n新帖二\n发帖人：alice\nhttps://bgm.tv/group/topic/474090"
	if sent[0] != want1 || sent[1] != want2 {
		t.Fatalf("sent mismatch:\ngot[0]: %q\ngot[1]: %q", sent[0], sent[1])
	}
	if got := store.vals[configKey]; got != "474090" {
		t.Fatalf("watermark = %q, want 474090", got)
	}

	// Send failure stops and preserves watermark so next poll retries.
	sent = nil
	failSend = true
	body = `{"data":[{"id":474095,"title":"失败重试帖","creator":{"username":"u3","nickname":"测试"}}]}`
	if err := w.Poll(context.Background()); err == nil {
		t.Fatal("expected error on send failure")
	}
	if got := store.vals[configKey]; got != "474090" {
		t.Fatalf("watermark advanced on send failure: %q", got)
	}

	// Restart (fresh Watcher with same store) resumes from 474090 and sends 474095.
	failSend = false
	w2 := &Watcher{
		URL:    w.URL,
		Client: client,
		Store:  store,
		Send:   w.Send,
	}
	if err := w2.Poll(context.Background()); err != nil {
		t.Fatalf("retry poll: %v", err)
	}
	if len(sent) != 1 || !strings.Contains(sent[0], "474095") {
		t.Fatalf("expected retry of 474095, got %v", sent)
	}
	if got := store.vals[configKey]; got != "474095" {
		t.Fatalf("watermark = %q, want 474095", got)
	}
}
