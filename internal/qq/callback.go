package qq

import (
	"crypto/ed25519"
	"encoding/hex"
	"encoding/json"
	"io"
	"log/slog"
	"net/http"
)

// Webhook opcodes.
const (
	opDispatch = 0
	opValidate = 13
)

// Callback serves the open platform's webhook. The aggregator never acts on
// events: it answers the callback-URL validation and logs every group_openid
// it sees, so the operator can copy the right one into QQ_GROUP_OPENID.
func Callback(secret, groupOpenID string) http.HandlerFunc {
	if secret == "" {
		return http.NotFound
	}
	priv := signingKey(secret)
	pub := priv.Public().(ed25519.PublicKey)
	return func(w http.ResponseWriter, r *http.Request) {
		body, err := io.ReadAll(http.MaxBytesReader(w, r.Body, 64<<10))
		if err != nil {
			http.Error(w, "bad body", http.StatusBadRequest)
			return
		}
		var p struct {
			Op int             `json:"op"`
			D  json.RawMessage `json:"d"`
			T  string          `json:"t"`
		}
		if err := json.Unmarshal(body, &p); err != nil {
			http.Error(w, "bad json", http.StatusBadRequest)
			return
		}
		switch p.Op {
		case opValidate:
			var v struct {
				PlainToken string `json:"plain_token"`
				EventTs    string `json:"event_ts"`
			}
			if err := json.Unmarshal(p.D, &v); err != nil || v.PlainToken == "" {
				http.Error(w, "bad validation payload", http.StatusBadRequest)
				return
			}
			resp, _ := json.Marshal(struct {
				PlainToken string `json:"plain_token"`
				Signature  string `json:"signature"`
			}{v.PlainToken, hex.EncodeToString(ed25519.Sign(priv, []byte(v.EventTs+v.PlainToken)))})
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write(resp)
			slog.Info("qq: callback URL validated")
		case opDispatch:
			if !verify(pub, r.Header, body) {
				http.Error(w, "bad signature", http.StatusUnauthorized)
				return
			}
			logEvent(p.T, p.D, groupOpenID)
			w.Header().Set("Content-Type", "application/json")
			_, _ = io.WriteString(w, `{"op":12,"d":0}`)
		default:
			http.Error(w, "unsupported op", http.StatusBadRequest)
		}
	}
}

// signingKey derives the bot's Ed25519 key: the secret, repeated to fill a
// seed and truncated to its size. secret must not be empty.
func signingKey(secret string) ed25519.PrivateKey {
	seed := secret
	for len(seed) < ed25519.SeedSize {
		seed += seed
	}
	return ed25519.NewKeyFromSeed([]byte(seed[:ed25519.SeedSize]))
}

// verify checks the platform's signature over timestamp + body.
func verify(pub ed25519.PublicKey, h http.Header, body []byte) bool {
	sig, err := hex.DecodeString(h.Get("X-Signature-Ed25519"))
	ts := h.Get("X-Signature-Timestamp")
	if err != nil || len(sig) != ed25519.SignatureSize || ts == "" {
		return false
	}
	return ed25519.Verify(pub, append([]byte(ts), body...), sig)
}

func logEvent(event string, d json.RawMessage, configured string) {
	var e struct {
		GroupOpenID string `json:"group_openid"`
	}
	_ = json.Unmarshal(d, &e)
	if e.GroupOpenID == "" {
		slog.Info("qq: callback event", "event", event)
		return
	}
	match := e.GroupOpenID == configured
	if match && (event == "GROUP_DEL_ROBOT" || event == "GROUP_MSG_REJECT") {
		slog.Warn("qq: configured group stopped accepting bot messages; alerts will fail", "event", event, "group_openid", e.GroupOpenID)
		return
	}
	slog.Info("qq: group event", "event", event, "group_openid", e.GroupOpenID, "configured", match)
}
