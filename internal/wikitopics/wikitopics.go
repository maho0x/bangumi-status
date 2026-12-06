// Package wikitopics polls the Bangumi wiki group's topic list and announces
// newly created topics to a QQ group.
package wikitopics

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"slices"
	"strconv"
	"strings"
	"time"
)

const configKey = "wiki_group_last_topic_id"

// ConfigStore persists the highest announced topic ID across restarts.
type ConfigStore interface {
	GetConfig(ctx context.Context, key string) (string, bool, error)
	SetConfig(ctx context.Context, key, value string) error
}

// Topic is one entry returned by next.bgm.tv/p1/groups/wiki/topics.
type Topic struct {
	ID        int64  `json:"id"`
	Title     string `json:"title"`
	CreatedAt int64  `json:"createdAt"`
	Creator   struct {
		Username string `json:"username"`
		Nickname string `json:"nickname"`
	} `json:"creator"`
}

// Watcher polls for new wiki group topics and announces them in ascending ID
// order. Bumped older topics (id <= lastID) are ignored.
type Watcher struct {
	URL       string
	UserAgent string
	Client    *http.Client
	Store     ConfigStore
	Send      func(text string) bool

	lastID int64
}

// Poll fetches the latest topics and announces any whose ID exceeds the stored
// watermark. On first run (no stored watermark), it records the current highest
// ID without sending historical posts.
func (w *Watcher) Poll(ctx context.Context) error {
	if w.Store == nil || w.Send == nil {
		return errors.New("wiki topics watcher is not configured")
	}
	if w.lastID == 0 {
		raw, ok, err := w.Store.GetConfig(ctx, configKey)
		if err != nil {
			return fmt.Errorf("load watermark: %w", err)
		}
		if ok {
			id, err := strconv.ParseInt(strings.TrimSpace(raw), 10, 64)
			if err != nil || id <= 0 {
				return fmt.Errorf("invalid stored watermark %q", raw)
			}
			w.lastID = id
		}
	}

	topics, err := w.fetch(ctx)
	if err != nil {
		return err
	}
	if len(topics) == 0 {
		return nil
	}

	var maxID int64
	for _, t := range topics {
		if t.ID > maxID {
			maxID = t.ID
		}
	}
	if maxID <= 0 {
		return nil
	}

	if w.lastID == 0 {
		if err := w.Store.SetConfig(ctx, configKey, strconv.FormatInt(maxID, 10)); err != nil {
			return fmt.Errorf("seed watermark: %w", err)
		}
		w.lastID = maxID
		slog.Info("wiki topics watcher initialized", "last_id", maxID)
		return nil
	}

	var fresh []Topic
	for _, t := range topics {
		if t.ID > w.lastID {
			fresh = append(fresh, t)
		}
	}
	if len(fresh) == 0 {
		return nil
	}
	slices.SortFunc(fresh, func(a, b Topic) int {
		if a.ID < b.ID {
			return -1
		}
		if a.ID > b.ID {
			return 1
		}
		return 0
	})

	for _, t := range fresh {
		if !w.Send(FormatMessage(t)) {
			return fmt.Errorf("send topic %d failed", t.ID)
		}
		w.lastID = t.ID
		if err := w.Store.SetConfig(ctx, configKey, strconv.FormatInt(t.ID, 10)); err != nil {
			slog.Warn("wiki topics persist watermark failed", "id", t.ID, "err", err)
		}
		slog.Info("wiki topic announced", "id", t.ID, "title", t.Title)
	}
	return nil
}

func (w *Watcher) fetch(ctx context.Context) ([]Topic, error) {
	ctx, cancel := context.WithTimeout(ctx, 15*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, w.URL, nil)
	if err != nil {
		return nil, err
	}
	if w.UserAgent != "" {
		req.Header.Set("User-Agent", w.UserAgent)
	}
	req.Header.Set("Accept", "application/json")
	client := w.Client
	if client == nil {
		client = http.DefaultClient
	}
	resp, err := client.Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("HTTP %d", resp.StatusCode)
	}
	body, err := io.ReadAll(io.LimitReader(resp.Body, 1<<20))
	if err != nil {
		return nil, fmt.Errorf("read: %w", err)
	}
	var payload struct {
		Data []Topic `json:"data"`
	}
	if err := json.Unmarshal(body, &payload); err != nil {
		return nil, fmt.Errorf("decode: %w", err)
	}
	return payload.Data, nil
}

// FormatMessage renders a concise QQ notification for a new wiki group topic.
func FormatMessage(t Topic) string {
	author := strings.TrimSpace(t.Creator.Nickname)
	if author == "" {
		author = strings.TrimSpace(t.Creator.Username)
	}
	if author == "" {
		author = "未知用户"
	}
	title := strings.TrimSpace(t.Title)
	if title == "" {
		title = fmt.Sprintf("话题 #%d", t.ID)
	}
	return fmt.Sprintf("维基小组新帖\n%s\n发帖人：%s\nhttps://bgm.tv/group/topic/%d", title, author, t.ID)
}
