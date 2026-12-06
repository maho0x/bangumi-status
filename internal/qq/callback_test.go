package qq

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

// The validation vector is the open platform documentation's example. The
// dispatch vector comes from the official Go SDK's tests
// (tencent-connect/botgo interaction/signature); the documentation's own
// dispatch demo signature does not verify against its own inputs.

func TestCallbackValidation(t *testing.T) {
	h := Callback("DG5g3B4j9X2KOErG", "")
	req := httptest.NewRequest(http.MethodPost, "/api/qqbot/callback",
		strings.NewReader(`{"d":{"plain_token":"Arq0D5A61EgUu4OxUvOp","event_ts":"1725442341"},"op":13}`))
	rec := httptest.NewRecorder()
	h(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("status %d: %s", rec.Code, rec.Body)
	}
	var got struct {
		PlainToken string `json:"plain_token"`
		Signature  string `json:"signature"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &got); err != nil {
		t.Fatal(err)
	}
	const want = "87befc99c42c651b3aac0278e71ada338433ae26fcb24307bdc5ad38c1adc2d01bcfcadc0842edac85e85205028a1132afe09280305f13aa6909ffc2d652c706"
	if got.PlainToken != "Arq0D5A61EgUu4OxUvOp" || got.Signature != want {
		t.Fatalf("got %+v", got)
	}
}

func TestCallbackDispatchSignature(t *testing.T) {
	h := Callback("123456abcdef", "")
	const (
		body = `{"id":"ROBOT1.0_veoihSEXDc8Q.g-6eLpNIa11bH8MisOjn-m-LKxCPntMk6exUXgcWCGpVO7L2QKTNZzjZzFFDSbiOFcqAPWyVA!!","content":"哦一下","timestamp":"2024-10-15T16:33:15+08:00","author":{"id":"675860273","user_openid":"675860273"}}`
		ts   = "1728981195"
		sig  = "e949b5b94ef4103df903fb031d1d16e358db3db83e79e117edd404c8508be3ce8a76d7bad1bed353194c126a1a5915b4ad8b5288c1191cc53a12acffccd82004"
	)
	cases := []struct {
		name, body, ts, sig string
		code                int
	}{
		{"valid", body, ts, sig, http.StatusOK},
		{"tampered body", strings.Replace(body, "哦一下", "哦两下", 1), ts, sig, http.StatusUnauthorized},
		{"wrong timestamp", body, "1728981196", sig, http.StatusUnauthorized},
		{"missing signature", body, ts, "", http.StatusUnauthorized},
		{"malformed signature", body, ts, "zz", http.StatusUnauthorized},
	}
	for _, c := range cases {
		req := httptest.NewRequest(http.MethodPost, "/api/qqbot/callback", strings.NewReader(c.body))
		req.Header.Set("X-Signature-Ed25519", c.sig)
		req.Header.Set("X-Signature-Timestamp", c.ts)
		rec := httptest.NewRecorder()
		h(rec, req)
		if rec.Code != c.code {
			t.Errorf("%s: status %d, want %d", c.name, rec.Code, c.code)
		}
		if c.code == http.StatusOK && rec.Body.String() != `{"op":12,"d":0}` {
			t.Errorf("%s: ack %q", c.name, rec.Body)
		}
	}
}

func TestCallbackRejectsGarbage(t *testing.T) {
	h := Callback("secret", "")
	for _, body := range []string{"not json", `{"op":13,"d":{}}`, `{"op":2}`} {
		rec := httptest.NewRecorder()
		h(rec, httptest.NewRequest(http.MethodPost, "/api/qqbot/callback", strings.NewReader(body)))
		if rec.Code != http.StatusBadRequest {
			t.Errorf("%q: status %d", body, rec.Code)
		}
	}
}
